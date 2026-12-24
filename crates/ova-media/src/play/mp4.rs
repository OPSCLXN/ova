//! Where the pictures of an MP4 or QuickTime file are, and when each is shown
//! (ISO/IEC 14496-12).
//!
//! These files come from other people. Every number in them is checked before it is
//! used, nothing is set aside according to what they announce, and what makes no
//! sense ends the reading there: what comes before is still played.

use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

use crate::MediaError;

/// Pictures in a film, at most: more than nine hours at sixty a second.
const MOST_PICTURES: usize = 2_000_000;

/// The sounds that come in packets. For others, a sample is really one sample: there
/// would be far too many to list.
const IN_PACKETS: [[u8; 4]; 5] = [*b"mp4a", *b"Opus", *b"fLaC", *b"alac", *b".mp3"];

/// Room taken by what describes a film, at most.
const LARGEST_DESCRIPTION: u64 = 64 << 20;

/// Tracks in a file, at most.
const MOST_TRACKS: usize = 64;

/// Boxes at the top of a file, at most. There are two for each piece of a film meant
/// to be received little by little.
const MOST_BOXES: usize = 1_000_000;

/// A picture of a film, or a piece of its sound: where it is in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Its first byte.
    pub offset: u64,
    /// When it is shown or heard, in [`Track::scale`]. Negative if that is before the
    /// film begins.
    pub at: i64,
    /// How many bytes it has.
    pub size: u32,
    /// Which of [`Track::descriptions`] it follows.
    pub description: u16,
    /// Whether the film can be joined there.
    pub key: bool,
}

/// Which part of a track is played, and when.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Span {
    /// How long after the beginning.
    pub delay: Duration,
    /// From where in the track: what is before was cut out.
    pub begin: Duration,
    /// For how long, if not up to its end.
    pub lasts: Option<Duration>,
}

/// The pictures of a film, or its sound.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Track {
    /// Its number in the file.
    pub id: u32,
    /// What it is compressed with.
    pub codec: [u8; 4],
    /// What the codec must know first, and each picture says which it follows.
    pub descriptions: Vec<Vec<u8>>,
    /// Which part of it is played.
    pub span: Span,
    /// The pictures or the pieces of sound, in the order they were compressed. Empty for
    /// a sound that does not come in packets.
    pub samples: Vec<Sample>,
    /// Units of time in a second.
    pub scale: u32,
    /// The size they are shown at, before being turned.
    pub size: (u32, u32),
    /// The size they are said to have.
    pub stored: (u32, u32),
    /// How many quarters clockwise to turn them.
    pub turns: u8,
    /// When it is over, in [`Self::scale`].
    pub end: i64,
}

impl Track {
    /// A moment in the units of the track.
    pub fn units(&self, at: Duration) -> i64 {
        let units = at.as_micros() * u128::from(self.scale) / 1_000_000;
        i64::try_from(units).unwrap_or(i64::MAX)
    }

    /// The other way round.
    fn time(&self, units: i64) -> Duration {
        time(u64::try_from(units).unwrap_or(0), self.scale)
    }
}

/// What an MP4 file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Movie {
    /// Its film, if it has one.
    pub film: Option<Track>,
    /// Its sound, if it has one.
    pub sound: Option<Track>,
    /// How long it lasts.
    pub length: Duration,
    /// Whether it is made of several extracts put together.
    pub is_montage: bool,
}

fn damaged() -> MediaError {
    MediaError::Decode("fichier abîmé".into())
}

/// How long so many units are, when there are `scale` in a second.
pub fn time(units: u64, scale: u32) -> Duration {
    let micros = u128::from(units) * 1_000_000 / u128::from(scale.max(1));
    Duration::from_micros(u64::try_from(micros).unwrap_or(u64::MAX))
}

/// Takes numbers from the beginning of some bytes.
trait Numbers {
    fn skip(&mut self, count: usize) -> Option<()>;
    fn u16(&mut self) -> Option<u16>;
    fn u32(&mut self) -> Option<u32>;
    fn u64(&mut self) -> Option<u64>;
    /// Four bytes or eight.
    fn either(&mut self, long: bool) -> Option<u64>;
}

impl Numbers for &[u8] {
    fn skip(&mut self, count: usize) -> Option<()> {
        *self = self.get(count..)?;
        Some(())
    }

    fn u16(&mut self) -> Option<u16> {
        let (first, rest) = self.split_first_chunk()?;
        *self = rest;
        Some(u16::from_be_bytes(*first))
    }

    fn u32(&mut self) -> Option<u32> {
        let (first, rest) = self.split_first_chunk()?;
        *self = rest;
        Some(u32::from_be_bytes(*first))
    }

    fn u64(&mut self) -> Option<u64> {
        let (first, rest) = self.split_first_chunk()?;
        *self = rest;
        Some(u64::from_be_bytes(*first))
    }

    fn either(&mut self, long: bool) -> Option<u64> {
        if long {
            self.u64()
        } else {
            self.u32().map(u64::from)
        }
    }
}

/// The boxes that follow each other in `data`: what each is, and what it holds.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let size = data.u32()?;
        let (kind, rest) = data.split_first_chunk::<4>()?;
        data = rest;
        let size = match size {
            0 => data.len(),
            1 => usize::try_from(data.u64()?.checked_sub(16)?).ok()?,
            n => (n as usize).checked_sub(8)?,
        };
        let (body, next) = data.split_at_checked(size)?;
        data = next;
        Some((*kind, body))
    })
}

fn find<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|(k, _)| k == kind).map(|(_, body)| body)
}

/// The version of a box, its flags, and the rest.
fn versioned(mut data: &[u8]) -> Option<(u32, u32, &[u8])> {
    let first = data.u32()?;
    Some((first >> 24, first & 0x00FF_FFFF, data))
}

/// A box that is a list of rows of `N` bytes. There may be fewer than it says.
fn rows<const N: usize>(data: Option<&[u8]>) -> &[[u8; N]] {
    let Some((_, _, mut data)) = data.and_then(versioned) else {
        return &[];
    };
    let count = data.u32().unwrap_or(0) as usize;
    let rows = data.as_chunks::<N>().0;
    &rows[..count.min(rows.len())]
}

fn first_u32(row: &[u8]) -> u32 {
    row.first_chunk().map_or(0, |b| u32::from_be_bytes(*b))
}

/// Rows that each hold a number of samples and what these have in common, one sample
/// at a time.
struct Runs<'a> {
    rows: std::slice::Iter<'a, [u8; 8]>,
    left: u32,
    value: u32,
}

impl<'a> Runs<'a> {
    fn new(rows: &'a [[u8; 8]]) -> Self {
        Self {
            rows: rows.iter(),
            left: 0,
            value: 0,
        }
    }

    /// What the next sample has; the same as the last when there are no more rows.
    fn next(&mut self) -> u32 {
        while self.left == 0 {
            let Some(row) = self.rows.next() else {
                return self.value;
            };
            (self.left, self.value) = (first_u32(row), first_u32(&row[4..]));
        }
        self.left -= 1;
        self.value
    }
}

/// What the pieces of a film leave out when it is as usual.
#[derive(Debug, Clone, Copy, Default)]
struct Usual {
    description: u32,
    lasts: u32,
    size: u32,
    flags: u32,
}

/// What is known of a track while reading.
#[derive(Debug, Default)]
struct Reading {
    is_film: bool,
    enabled: bool,
    /// Whether it is the film, or the sound, that is played.
    chosen: bool,
    track: Track,
    is_montage: bool,
    /// The part of it that is played, in its own units: from, and how long.
    cut: (i64, Option<i64>),
    /// In its own units as well.
    delay: i64,
    usual: Usual,
    /// When the next picture is decompressed.
    clock: i64,
}

/// What is known of a file while reading.
#[derive(Debug, Default)]
struct Reader {
    tracks: Vec<Reading>,
    /// Samples counted so far, whatever they are.
    counted: usize,
}

impl Movie {
    /// Read what a file of `len` bytes says of itself.
    ///
    /// # Errors
    /// [`MediaError::Io`] if it cannot be read, [`MediaError::Decode`] if it does not
    /// hold anything known.
    pub fn read(file: &mut (impl Read + Seek), len: u64) -> Result<Self, MediaError> {
        let mut reader = Reader::default();
        let mut at = 0;
        for _ in 0..MOST_BOXES {
            let mut head = Vec::with_capacity(16);
            file.seek(SeekFrom::Start(at))?;
            file.by_ref().take(16).read_to_end(&mut head)?;
            let mut rest = &head[..];
            let (Some(size), Some(kind)) = (rest.u32(), rest.u32()) else {
                break;
            };
            let (start, size) = match size {
                0 => (8, len - at),
                1 => (16, rest.u64().unwrap_or(0)),
                n => (8, u64::from(n)),
            };
            let (Some(room), Some(next)) = (size.checked_sub(start), at.checked_add(size)) else {
                break;
            };
            let kind = kind.to_be_bytes();
            if [*b"moov", *b"moof"].contains(&kind) && next <= len {
                if room > LARGEST_DESCRIPTION {
                    return Err(damaged());
                }
                let mut body = Vec::new();
                file.seek(SeekFrom::Start(at + start))?;
                file.by_ref().take(room).read_to_end(&mut body)?;
                if kind == *b"moof" {
                    reader.read_piece(&body, at);
                } else if reader.tracks.is_empty() {
                    reader.read_tracks(&body);
                }
            }
            if next >= len {
                break;
            }
            at = next;
        }
        if reader.tracks.is_empty() {
            return Err(damaged());
        }
        Ok(reader.finish())
    }
}

impl Reader {
    fn read_tracks(&mut self, movie: &[u8]) -> Option<()> {
        let (version, _, mut head) = versioned(find(movie, b"mvhd")?)?;
        head.skip(if version == 1 { 16 } else { 8 })?;
        let scale = head.u32().filter(|s| *s > 0)?;

        let tracks = boxes(movie).filter(|(kind, _)| kind == b"trak");
        let (mut read, tables): (Vec<_>, Vec<_>) = tracks
            .filter_map(|(_, body)| read_track(body, scale))
            .take(MOST_TRACKS)
            .unzip();
        for (_, body) in find(movie, b"mvex").into_iter().flat_map(boxes) {
            let Some((_, _, mut rest)) = versioned(body) else {
                continue;
            };
            let row = [(); 5].map(|()| rest.u32());
            let [Some(id), Some(description), Some(lasts), Some(size), Some(flags)] = row else {
                continue; // it is something else
            };
            for track in read.iter_mut().filter(|t| t.track.id == id) {
                track.usual = Usual {
                    description,
                    lasts,
                    size,
                    flags,
                };
            }
        }
        for is_film in [true, false] {
            // The cover of a song is a film too, that nobody turned on.
            let mut fit = read
                .iter()
                .enumerate()
                .filter(|(_, t)| t.is_film == is_film);
            let on = fit.clone().find(|(_, t)| t.enabled);
            if let Some((i, _)) = on.or_else(|| fit.next()) {
                read[i].chosen = true;
                if read[i].is_listed() {
                    read[i].read_samples(tables[i]);
                }
            }
        }
        self.tracks = read;
        Some(())
    }

    /// Read a piece of a film that comes in several (8.8), and begins at `at`.
    fn read_piece(&mut self, data: &[u8], at: u64) {
        let mut end = at;
        for (_, body) in boxes(data).filter(|(kind, _)| kind == b"traf") {
            match self.read_track_piece(body, at, end) {
                Some(then) => end = then,
                None => return,
            }
        }
    }

    /// Read what a piece has for one track. `before` is where the one before ended,
    /// for those that do not say where they begin; returns the same for the next.
    fn read_track_piece(&mut self, data: &[u8], piece: u64, before: u64) -> Option<u64> {
        const NEEDS_OTHERS: u32 = 1 << 16;
        let (_, flags, mut head) = versioned(find(data, b"tfhd")?)?;
        let has = |flag: u32| flags & flag != 0;
        let id = head.u32()?;
        let mut other = Reading::default();
        let track = self.tracks.iter_mut().find(|t| t.track.id == id);
        let track = track.unwrap_or(&mut other);
        let base = if has(1) {
            head.u64()?
        } else if has(0x2_0000) {
            piece
        } else {
            before
        };
        let mut usual = track.usual;
        for (flag, value) in [
            (2, &mut usual.description),
            (8, &mut usual.lasts),
            (16, &mut usual.size),
            (32, &mut usual.flags),
        ] {
            if has(flag) {
                *value = head.u32()?;
            }
        }
        if let Some((version, _, mut when)) = find(data, b"tfdt").and_then(versioned) {
            let clock = when.either(version == 1)?;
            track.clock = i64::try_from(clock).unwrap_or(i64::MAX);
        }
        let mut offset = base;
        for (_, run) in boxes(data).filter(|(kind, _)| kind == b"trun") {
            let (_, flags, mut run) = versioned(run)?;
            let has = |flag: u32| flags & flag != 0;
            let count = run.u32()?;
            if has(1) {
                offset = base.checked_add_signed(run.u32()?.cast_signed().into())?;
            }
            let mut of_first = if has(4) { Some(run.u32()?) } else { None };
            for _ in 0..count {
                self.counted += 1;
                if self.counted > 2 * MOST_PICTURES {
                    return None;
                }
                let lasts = if has(0x100) { run.u32()? } else { usual.lasts };
                let size = if has(0x200) { run.u32()? } else { usual.size };
                let flags = if has(0x400) { run.u32()? } else { usual.flags };
                let flags = of_first.take().unwrap_or(flags);
                let later = if has(0x800) { run.u32()? } else { 0 };
                let sample = Sample {
                    offset,
                    at: 0,
                    size,
                    description: usual.description.saturating_sub(1) as u16,
                    key: flags & NEEDS_OTHERS == 0,
                };
                track.add(sample, later.cast_signed().into(), lasts);
                offset = offset.checked_add(size.into())?;
            }
        }
        Some(offset)
    }

    fn finish(self) -> Movie {
        let mut movie = Movie::default();
        for t in self.tracks.into_iter().filter(|t| t.chosen) {
            let mut track = t.track;
            if let Some(lasts) = t.cut.1 {
                track.end = track.end.min(t.delay.saturating_add(lasts));
            }
            movie.is_montage |= t.is_montage;
            movie.length = movie.length.max(track.time(track.end));
            let place = if t.is_film {
                &mut movie.film
            } else {
                &mut movie.sound
            };
            *place = Some(track);
        }
        movie
    }
}

/// What an AAC decoder must know first, from what describes a sound: the box called
/// `esds` (ISO/IEC 14496-1, 7.2.6), or nothing if it is something else.
fn aac_settings(about: &[u8]) -> Option<&[u8]> {
    /// What a descriptor is, what it holds, and what comes after.
    fn descriptor(mut data: &[u8]) -> Option<(u8, &[u8])> {
        let (kind, rest) = data.split_first()?;
        data = rest;
        let mut len = 0;
        for _ in 0..4 {
            let (byte, rest) = data.split_first()?;
            data = rest;
            len = len << 7 | usize::from(byte & 0x7F);
            if byte & 0x80 == 0 {
                break;
            }
        }
        Some((*kind, data.get(..len)?))
    }

    let mut head = about.get(8..)?;
    // QuickTime says more, and puts the box in another.
    let more = match head.u16()? {
        1 => 16,
        2 => 36,
        _ => 0,
    };
    let inner = about.get(28 + more..)?;
    let within = || find(find(inner, b"wave")?, b"esds");
    let (_, _, data) = versioned(find(inner, b"esds").or_else(within)?)?;
    let (3, stream) = descriptor(data)? else {
        return None;
    };
    let flags = *stream.get(2)?;
    let mut rest = stream.get(3..)?;
    for (flag, more) in [(0x80, 2), (0x40, 1), (0x20, 2)] {
        if flags & flag != 0 {
            let address = if flag == 0x40 {
                usize::from(*rest.first()?)
            } else {
                0
            };
            rest.skip(more + address)?;
        }
    }
    let (4, decoder) = descriptor(rest)? else {
        return None;
    };
    let is_aac = matches!(decoder.first()?, 0x40 | 0x66..=0x68);
    match descriptor(decoder.get(13..)?)? {
        (5, settings) if is_aac => Some(settings),
        _ => None,
    }
}

/// Read what is said of a track. Also returns its tables.
fn read_track(data: &[u8], movie_scale: u32) -> Option<(Reading, &[u8])> {
    let mut reading = Reading::default();
    let (version, flags, mut head) = versioned(find(data, b"tkhd")?)?;
    head.skip(if version == 1 { 16 } else { 8 })?;
    reading.track.id = head.u32()?;
    reading.enabled = flags & 1 == 1;
    head.skip(if version == 1 { 12 } else { 8 } + 16)?;
    let mut matrix = [0; 9];
    for m in &mut matrix {
        *m = head.u32()?.cast_signed();
    }
    let shown = (head.u32()? >> 16, head.u32()? >> 16);

    let media = find(data, b"mdia")?;
    let (version, _, mut head) = versioned(find(media, b"mdhd")?)?;
    head.skip(if version == 1 { 16 } else { 8 })?;
    reading.track.scale = head.u32().filter(|s| *s > 0)?;
    let lasts = head.either(version == 1).unwrap_or(0);
    let handler = find(media, b"hdlr")?.get(8..12)?;
    reading.is_film = handler == b"vide";
    if !reading.is_film && handler != b"soun" {
        return None;
    }
    if let Some(edits) = find(data, b"edts").and_then(|e| find(e, b"elst")) {
        reading.read_edits(edits, movie_scale);
    }
    let table = find(find(media, b"minf")?, b"stbl")?;
    let (_, _, mut entries) = versioned(find(table, b"stsd")?)?;
    entries.skip(4)?;
    if !reading.is_film {
        let (codec, about) = boxes(entries).next()?;
        reading.track.codec = codec;
        reading.track.descriptions = aac_settings(about)
            .map(<[u8]>::to_vec)
            .into_iter()
            .collect();
        // In case nothing else says it.
        let lasts = i64::try_from(lasts).unwrap_or(0);
        let end = lasts.saturating_sub(reading.cut.0);
        reading.track.end = end.saturating_add(reading.delay).max(0);
        return Some((reading, table));
    }

    let track = &mut reading.track;
    track.turns = match matrix {
        [_, b, _, c, ..] if b > 0 && c < 0 => 1,
        [a, _, _, _, d, ..] if a < 0 && d < 0 => 2,
        [_, b, _, c, ..] if b < 0 && c > 0 => 3,
        _ => 0,
    };
    let mut size = (0, 0);
    for (codec, body) in boxes(entries).take(MOST_TRACKS) {
        // Sizes, a name, and much that nobody uses come first.
        let (mut head, inner) = body.split_at_checked(78)?;
        if track.descriptions.is_empty() {
            track.codec = codec;
            head.skip(24)?;
            size = (head.u16()?.into(), head.u16()?.into());
        }
        let about = find(inner, b"avcC").filter(|_| codec == track.codec);
        track.descriptions.push(about.unwrap_or_default().to_vec());
    }
    // The pictures can be meant to be shown with other proportions than theirs.
    track.stored = size;
    track.size = match shown {
        (0, _) | (_, 0) => size,
        shown => shown,
    };
    Some((reading, table))
}

impl Reading {
    /// Which part of the track is played (8.6.6). Several make one only if they
    /// follow each other.
    fn read_edits(&mut self, data: &[u8], movie_scale: u32) -> Option<()> {
        let scale = self.track.scale;
        let to_track = |units: u64| {
            let units = u128::from(units) * u128::from(scale) / u128::from(movie_scale);
            i64::try_from(units).unwrap_or(i64::MAX)
        };
        let (version, _, mut rest) = versioned(data)?;
        let row = if version == 1 { 20 } else { 12 };
        let count = (rest.u32()? as usize).min(rest.len() / row);
        let mut delay = 0u64;
        let mut cut: Option<(i64, i64)> = None;
        for _ in 0..count {
            let lasts = rest.either(version == 1)?;
            let begin = match version {
                1 => rest.u64()?.cast_signed(),
                _ => rest.u32()?.cast_signed().into(),
            };
            rest.skip(4)?;
            match &mut cut {
                None if begin < 0 => delay = delay.saturating_add(lasts),
                None => cut = Some((begin, to_track(lasts))),
                Some((from, total)) => {
                    // Give or take a tenth of a second, as units differ.
                    let next = from.saturating_add(*total);
                    if begin.saturating_sub(next).unsigned_abs() > u64::from(scale / 10) {
                        self.is_montage = true;
                        break;
                    }
                    *total = total.saturating_add(to_track(lasts));
                }
            }
        }
        let (begin, lasts) = cut.unwrap_or_default();
        // Nothing means up to the end, whenever that is.
        let lasts = (lasts > 0).then_some(lasts);
        self.cut = (begin, lasts);
        self.delay = to_track(delay);
        self.track.span = Span {
            delay: time(delay, movie_scale),
            begin: self.track.time(begin),
            lasts: lasts.map(|l| self.track.time(l)),
        };
        Some(())
    }

    /// Whether each of its samples is worth being listed.
    fn is_listed(&self) -> bool {
        self.is_film || IN_PACKETS.contains(&self.track.codec)
    }

    /// Count a sample that is decompressed now and shown `later`.
    fn add(&mut self, sample: Sample, later: i64, lasts: u32) {
        let lasts = i64::from(lasts);
        if self.chosen && self.track.samples.len() < MOST_PICTURES {
            let shown = self.clock.saturating_add(later);
            let at = shown.saturating_sub(self.cut.0).saturating_add(self.delay);
            self.track.end = self.track.end.max(at.saturating_add(lasts));
            if self.is_listed() {
                self.track.samples.push(Sample { at, ..sample });
            }
        }
        self.clock = self.clock.saturating_add(lasts);
    }

    /// Read the tables that say where all the pictures are (8.6, 8.7).
    fn read_samples(&mut self, table: &[u8]) -> Option<()> {
        let table = |kind| find(table, kind);
        let mut lasts = Runs::new(rows(table(b"stts")));
        let mut later = Runs::new(rows(table(b"ctts")));
        let mut keys = table(b"stss").map(|k| rows::<4>(Some(k)).iter().peekable());
        let (_, _, mut sizes) = versioned(table(b"stsz")?)?;
        let (same, count) = (sizes.u32()?, sizes.u32()? as usize);
        let sizes = sizes.as_chunks::<4>().0;
        let count = if same == 0 {
            count.min(sizes.len())
        } else {
            count.min(MOST_PICTURES)
        };

        let near = rows::<4>(table(b"stco"))
            .iter()
            .map(|c| first_u32(c).into());
        let far = rows::<8>(table(b"co64")).iter();
        let chunks = near.chain(far.map(|c| u64::from_be_bytes(*c)));
        let mut groups = rows::<12>(table(b"stsc")).iter().peekable();
        let (mut in_each, mut description) = (0, 0);
        let mut number = 0;
        for (chunk, start) in chunks.enumerate() {
            while let Some(group) = groups.next_if(|g| first_u32(*g) as usize <= chunk + 1) {
                in_each = first_u32(&group[4..]) as usize;
                description = first_u32(&group[8..]).saturating_sub(1) as u16;
            }
            let mut offset: u64 = start;
            for _ in 0..in_each.min(count - number) {
                let size = if same == 0 {
                    first_u32(&sizes[number])
                } else {
                    same
                };
                number += 1;
                // Without a list, they all stand alone.
                let key = keys.as_mut().is_none_or(|keys| {
                    while keys
                        .next_if(|k| (first_u32(*k) as usize) < number)
                        .is_some()
                    {}
                    keys.next_if(|k| first_u32(*k) as usize == number).is_some()
                });
                let sample = Sample {
                    offset,
                    at: 0,
                    size,
                    description,
                    key,
                };
                self.add(sample, later.next().cast_signed().into(), lasts.next());
                offset = offset.saturating_add(size.into());
            }
            if number == count {
                break;
            }
        }
        Some(())
    }
}
