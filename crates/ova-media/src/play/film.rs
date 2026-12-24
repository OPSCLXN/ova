//! The pictures of MP4 and QuickTime files in H.264, which are most of the films that
//! people send: read here, without any other program.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

use super::mp4::Track;
use super::{Picture, Pictures, UNKNOWN};
use crate::video::{fitted, Colours, Matrix, OrderedDecoder, Sequence, YuvView};
use crate::MediaError;

/// Pixels of the largest picture decompressed here: 4K, whichever way it is held.
const LARGEST: u32 = 4096 * 2304;

/// Bytes of the largest picture.
const HEAVIEST: u32 = 32 << 20;

/// Pictures are not kept larger than this, which is more than terminals show.
const KEPT_WITHIN: (u32, u32) = (1920, 1080);

/// Damaged pictures in a row after which there is nothing to hope for.
const HOPELESS: usize = 300;

/// When pictures take too long to decompress, no more than this is left out at a time:
/// the film moves in jerks rather than not at all.
pub(super) const JERK: Duration = Duration::from_millis(250);

/// What an MP4 file says before its pictures.
#[derive(Debug)]
struct Description {
    /// How many bytes say how long each part of a picture is.
    prefix: usize,
    /// What the codec must be told first.
    head: Vec<u8>,
    looks: Option<Sequence>,
}

impl Description {
    /// Read the box called `avcC` (ISO/IEC 14496-15, 5.3.3.1).
    fn read(data: &[u8]) -> Option<Self> {
        let prefix = usize::from(data.get(4)? & 3) + 1;
        let mut head = Vec::new();
        let mut looks = None;
        let mut rest = data.get(5..)?;
        for mask in [0x1F, 0xFF] {
            let (count, after) = rest.split_first()?;
            rest = after;
            for _ in 0..count & mask {
                let (len, after) = rest.split_first_chunk::<2>()?;
                let (unit, after) = after.split_at_checked(u16::from_be_bytes(*len).into())?;
                rest = after;
                if looks.is_none() && mask == 0x1F {
                    looks = Sequence::read(unit.get(1..)?);
                }
                head.extend([0, 0, 0, 1]);
                head.extend(unit);
            }
        }
        Some(Self {
            prefix,
            head,
            looks,
        })
    }
}

/// Write a picture as the codec wants it: each part after a mark, rather than after
/// its length. Returns whether others need it, or `None` if it is cut short.
fn unwrap(data: &[u8], prefix: usize, out: &mut Vec<u8>) -> Option<bool> {
    let mut needed = false;
    let mut rest = data;
    out.clear();
    while !rest.is_empty() {
        let (len, after) = rest.split_at_checked(prefix)?;
        let len = len.iter().fold(0, |n, b| n << 8 | usize::from(*b));
        let (unit, after) = after.split_at_checked(len)?;
        rest = after;
        if let Some(first) = unit.first() {
            needed |= first & 0x60 != 0;
            out.extend([0, 0, 0, 1]);
            out.extend(unit);
        }
    }
    Some(needed)
}

/// Pictures made ahead of time.
#[derive(Debug, Default)]
struct Shelf {
    /// When each is shown, in the units of the track, and what it is.
    ready: VecDeque<(i64, Picture)>,
    /// Those shown before are of no use, nor those shown after.
    from: i64,
    until: i64,
    /// What they need: see [`Track`].
    scale: u32,
    turns: u8,
}

impl Shelf {
    fn put(&mut self, at: i64, seen: &YuvView<'_>) {
        if !(self.from..self.until).contains(&at) {
            return;
        }
        let mut size = (seen.width, seen.height);
        if size.0.saturating_mul(size.1) > KEPT_WITHIN.0 * KEPT_WITHIN.1.next_multiple_of(16) {
            size = fitted(size, KEPT_WITHIN);
        }
        let picture = Picture {
            at: time(at, self.scale),
            yuv: seen.sized(size).turned(self.turns),
        };
        self.ready.push_back((at, picture));
    }
}

/// The film of an MP4 file.
#[derive(Debug)]
pub struct Film {
    file: File,
    track: Track,
    descriptions: Vec<Description>,
    decoder: OrderedDecoder,
    /// The description the decoder was told of.
    told: Option<u16>,
    /// The next picture to decompress.
    next: usize,
    /// Where it was joined last: what follows and is shown before needs pictures that
    /// were left out.
    joined: Option<i64>,
    shelf: Shelf,
    /// The size to show them at.
    size: (u32, u32),
    colours: Colours,
    /// After something damaged, nothing is right until a picture that stands alone.
    lost: bool,
    /// Damaged pictures since the last good one.
    damaged: usize,
    /// When the last picture given back is shown, unless there was a jump since.
    given: Option<i64>,
    /// Pictures shown at that moment or before cannot be had by going on.
    passed: i64,
    raw: Vec<u8>,
    coded: Vec<u8>,
}

impl Film {
    /// The film described by `track` in this file.
    ///
    /// # Errors
    /// [`MediaError::Unsupported`] if it takes something else to read it.
    pub fn open(file: File, track: Track) -> Result<Self, MediaError> {
        if ![*b"avc1", *b"avc3"].contains(&track.codec) {
            return Err(MediaError::Unsupported(codec_name(track.codec)));
        }
        let read = |d: &Vec<u8>| Description::read(d);
        let descriptions: Option<Vec<_>> = track.descriptions.iter().map(read).collect();
        let descriptions = descriptions
            .filter(|d| !d.is_empty() && !track.samples.is_empty())
            .ok_or_else(|| MediaError::Decode("fichier abîmé".into()))?;
        let looks: Vec<Sequence> = descriptions.iter().filter_map(|d| d.looks).collect();
        if looks.iter().any(|l| !l.usual) {
            return Err(MediaError::Unsupported("H.264 professionnel"));
        }
        if looks.iter().any(|l| l.pixels > LARGEST) {
            return Err(MediaError::Unsupported("H.264 de très grande taille"));
        }
        let looks = looks.first();
        let mut size = track.size;
        if let Some((across, down)) = looks.map(|l| l.pixel_shape) {
            if size == track.stored && across != down {
                let width = u64::from(size.0) * u64::from(across) / u64::from(down);
                size.0 = width.clamp(1, 1 << 16) as u32;
            }
        }
        let pixels = size.0.saturating_mul(size.1);
        let colours = looks.and_then(|l| l.colours);
        let colours = colours.unwrap_or(Matrix::usual_for(pixels).into());
        if track.turns % 2 == 1 {
            size = (size.1, size.0);
        }
        let mut film = Self {
            file,
            descriptions,
            decoder: OrderedDecoder::new(LARGEST)?,
            told: None,
            next: 0,
            joined: None,
            shelf: Shelf {
                ready: VecDeque::new(),
                from: 0,
                until: track.end,
                scale: track.scale,
                turns: track.turns,
            },
            size,
            colours,
            lost: false,
            damaged: 0,
            given: None,
            passed: i64::MIN,
            raw: Vec::new(),
            coded: Vec::new(),
            track,
        };
        // Whether the codec understands this one is known by trying.
        let first = film.take_next(0)?;
        let first = first.ok_or_else(|| MediaError::Decode("film sans image".into()))?;
        film.shelf.ready.push_front(first);
        Ok(film)
    }

    /// When the picture on the screen at this moment was shown.
    fn shown_at(&self, moment: i64) -> i64 {
        let times = self.track.samples.iter().map(|s| s.at);
        times.filter(|at| *at <= moment).max().unwrap_or(0)
    }

    /// Go on from a picture that stands alone.
    fn join(&mut self, at: usize) -> Result<(), MediaError> {
        self.decoder = OrderedDecoder::new(LARGEST)?;
        self.told = None;
        self.next = at;
        self.joined = (at > 0).then(|| self.track.samples[at].at);
        self.passed = self.joined.map_or(i64::MIN, |at| at - 1);
        self.lost = false;
        Ok(())
    }

    /// The next picture that is not shown before `from`, in the units of the track.
    fn take_next(&mut self, from: i64) -> Result<Option<(i64, Picture)>, MediaError> {
        self.shelf.from = from;
        while self
            .shelf
            .ready
            .pop_front_if(|(at, _)| *at < from)
            .is_some()
        {}
        while self.shelf.ready.is_empty() {
            if self.next >= self.track.samples.len() {
                self.finish()?;
                break;
            }
            if let Err(e) = self.advance() {
                tracing::debug!("image {} : {e}", self.next);
                self.damaged += 1;
                if self.damaged > HOPELESS {
                    return Err(e);
                }
            }
        }
        self.damaged = 0;
        Ok(self.shelf.ready.pop_front())
    }

    /// Decompress the next picture.
    fn advance(&mut self) -> Result<(), MediaError> {
        let sample = self.track.samples[self.next];
        if self.lost {
            if !sample.key {
                self.next += 1;
                return Ok(());
            }
            self.join(self.next)?;
        }
        self.next += 1;
        if self.joined.is_some_and(|joined| sample.at < joined) {
            return Ok(());
        }
        self.lost = true; // unless all goes well
        if sample.size > HEAVIEST {
            return Err(MediaError::Decode("image trop lourde".into()));
        }
        self.raw.clear();
        self.file.seek(SeekFrom::Start(sample.offset))?;
        let mut piece = self.file.by_ref().take(sample.size.into());
        if piece.read_to_end(&mut self.raw)? < sample.size as usize {
            return Err(MediaError::Decode("fichier incomplet".into()));
        }
        let which = usize::from(sample.description).min(self.descriptions.len() - 1);
        let prefix = self.descriptions[which].prefix;
        let needed = unwrap(&self.raw, prefix, &mut self.coded)
            .ok_or_else(|| MediaError::Decode("image abîmée".into()))?;
        if !needed {
            self.lost = false;
            if sample.at < self.shelf.from {
                return Ok(()); // nobody will miss it
            }
        }
        if self.told != Some(sample.description) {
            if self.told.is_some() {
                self.finish()?;
            }
            self.decoder.push(&self.descriptions[which].head, 0)?;
            self.told = Some(sample.description);
        }
        if let Some((at, seen)) = self.decoder.push(&self.coded, sample.at)? {
            self.shelf.put(at, &seen);
        }
        self.lost = false;
        Ok(())
    }

    /// Take the last pictures from the decoder, and have a new one.
    fn finish(&mut self) -> Result<(), MediaError> {
        let decoder = std::mem::replace(&mut self.decoder, OrderedDecoder::new(LARGEST)?);
        let shelf = &mut self.shelf;
        decoder.finish(|at, seen| shelf.put(at, seen));
        Ok(())
    }
}

impl Pictures for Film {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn colours(&self) -> Colours {
        self.colours
    }

    fn next(&mut self, from: Duration) -> Result<Option<Picture>, MediaError> {
        // First comes what is on the screen by then.
        let mut from = self.shown_at(self.track.units(from));
        let mut before = self.given;
        let coming = self.track.samples[self.next..].iter();
        if let Some(skipped) = { coming }.rposition(|s| s.key && s.at <= from) {
            // A picture that stands alone is on the way: those before it do not matter.
            if skipped > 0 {
                self.join(self.next + skipped)?;
                before = before.and(self.joined);
            }
        }
        let soon = before.map(|at| at.saturating_add(self.track.units(JERK)));
        if let Some(soon) = soon.filter(|soon| *soon < from) {
            from = self.shown_at(soon);
        }
        let Some((at, picture)) = self.take_next(from)? else {
            return Ok(None);
        };
        self.given = Some(at);
        self.passed = at;
        Ok(Some(picture))
    }

    fn seek(&mut self, to: Duration) -> Result<(), MediaError> {
        self.given = None;
        let shown = self.shown_at(self.track.units(to));
        if self.passed < shown {
            return Ok(()); // it is on the way
        }
        let mut before = self.track.samples.iter();
        let joint = before.rposition(|s| s.key && s.at <= shown).unwrap_or(0);
        self.shelf.ready.clear();
        self.join(joint)
    }

    fn end(&self) -> Duration {
        let is_cut = self.lost && self.next >= self.track.samples.len();
        let end = if is_cut { self.passed } else { self.track.end };
        time(end, self.track.scale)
    }
}

/// A moment of a film, from its own units.
fn time(units: i64, scale: u32) -> Duration {
    super::mp4::time(u64::try_from(units).unwrap_or(0), scale)
}

/// What people call a codec.
#[must_use]
pub fn codec_name(codec: [u8; 4]) -> &'static str {
    match &codec {
        b"avc1" | b"avc3" => "H.264",
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => "HEVC (H.265)",
        b"av01" => "AV1",
        b"vp08" => "VP8",
        b"vp09" => "VP9",
        b"mp4v" => "MPEG-4",
        b"s263" | b"h263" => "H.263",
        b"jpeg" | b"mjpa" | b"mjpb" => "Motion JPEG",
        b"apcn" | b"apch" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "ProRes",
        _ => UNKNOWN,
    }
}
