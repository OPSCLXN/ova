//! The sound of files: songs, voice messages and what goes with films, without any
//! other program. Decoders are rented (symphonia, and the Opus of our calls); what
//! comes out is always the same, stereo at 48 kHz, without gaps.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use opus_pure::OpusDecoder;
use symphonia::core::audio::{Channels, Position};
use symphonia::core::codecs::audio::well_known as ids;
use symphonia::core::codecs::audio::{AudioCodecId, AudioCodecParameters, AudioDecoder};
use symphonia::core::codecs::video::{well_known as films, VideoCodecId};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::common::Limit;
use symphonia::core::errors::{Error, SeekErrorKind};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTag};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration as Units, Time, TimeBase, Timestamp};

use super::mp4::{self, Span, Track};
use super::{Music, Tags, UNKNOWN};
use crate::voice::SAMPLE_RATE;
use crate::{MediaError, Resampler};

/// Decoding begins this much before what is wanted: codecs need a run-up.
const RUN_UP: Duration = Duration::from_millis(100);

/// Times in files are rounded, or those of a recording as it went: what is off by less
/// is not a gap, and nobody notices.
const GAP: f64 = 0.03;

/// Samples a second that make sense.
const RATES: std::ops::RangeInclusive<u32> = 4_000..=768_000;

/// Longest Opus packet, in samples.
const OPUS_PACKET: usize = 5760;

/// Bytes of the largest cover, and of the longest title.
const COVER: usize = 16 << 20;
const TITLE: usize = 4 << 10;

/// Unreadable packets in a row after which there is nothing to hope for.
const HOPELESS: usize = 500;

/// Turns packets into sound.
enum Codec {
    Rented(Box<dyn AudioDecoder>),
    Opus {
        decoder: Box<OpusDecoder>,
        channels: usize,
        gain: f32,
        room: Vec<f32>,
    },
}

impl std::fmt::Debug for Codec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Rented(_) => "Rented",
            Self::Opus { .. } => "Opus",
        })
    }
}

impl Codec {
    fn new(params: &AudioCodecParameters) -> Result<Self, MediaError> {
        let unsupported = || MediaError::Unsupported(codec_name(params.codec));
        let channels = params.channels.as_ref().map_or(0, Channels::count);
        if params.codec == ids::CODEC_ID_VORBIS && channels > 2 {
            // The rented decoder mixes some of them up.
            return Err(unsupported());
        }
        if params.codec != ids::CODEC_ID_OPUS {
            let codecs = symphonia::default::get_codecs();
            let decoder = codecs.make_audio_decoder(params, &Default::default());
            return decoder.map(Self::Rented).map_err(|e| {
                tracing::info!("son illisible : {e}");
                unsupported()
            });
        }
        let head = params.extra_data.as_deref();
        let Some([b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', rest @ ..]) = head else {
            return Err(unsupported());
        };
        // In an MP4 file the version is 0, and numbers begin with their large end.
        let [version, channels @ 1..=2, _, _, _, _, _, _, a, b, ..] = *rest else {
            return Err(unsupported());
        };
        let gain = match version {
            0 => i16::from_be_bytes([a, b]),
            _ => i16::from_le_bytes([a, b]),
        };
        let decoder = OpusDecoder::new(SAMPLE_RATE as i32, channels.into());
        Ok(Self::Opus {
            decoder: Box::new(decoder.map_err(|e| MediaError::Decode(format!("Opus : {e}")))?),
            channels: channels.into(),
            // In 256ths of a decibel.
            gain: 10f32.powf(f32::from(gain) / (20.0 * 256.0)),
            room: vec![0.0; OPUS_PACKET * usize::from(channels)],
        })
    }

    fn reset(&mut self) {
        match self {
            Self::Rented(decoder) => decoder.reset(),
            Self::Opus {
                decoder, channels, ..
            } => {
                if let Ok(new) = OpusDecoder::new(SAMPLE_RATE as i32, *channels) {
                    **decoder = new;
                }
            }
        }
    }

    /// Turn a packet into stereo sound. Returns its samples per second.
    fn decode(&mut self, packet: &Packet, out: &mut Vec<f32>) -> Option<u32> {
        match self {
            Self::Rented(decoder) => {
                let sound = decoder.decode(packet).ok()?;
                let mut all: Vec<f32> = Vec::new();
                sound.copy_to_vec_interleaved(&mut all);
                to_stereo(&all, sound.spec().channels(), out);
                Some(sound.spec().rate())
            }
            Self::Opus {
                decoder,
                channels,
                gain,
                room,
            } => {
                if packet.data.is_empty() {
                    return None;
                }
                let count = decoder.decode(&packet.data, OPUS_PACKET, room).ok()?;
                let all = room.get(..count * *channels)?;
                for frame in all.chunks_exact(*channels) {
                    let (left, right) = (frame[0], frame[*channels - 1]);
                    out.extend([left, right].map(|s| (s * *gain).clamp(-4.0, 4.0)));
                }
                Some(SAMPLE_RATE)
            }
        }
    }
}

/// How much of a channel goes to the left and to the right.
fn share(position: Position) -> (f32, f32) {
    const ASIDE: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let left = Position::FRONT_LEFT | Position::FRONT_LEFT_CENTER | Position::FRONT_LEFT_WIDE;
    let right = Position::FRONT_RIGHT | Position::FRONT_RIGHT_CENTER | Position::FRONT_RIGHT_WIDE;
    let around_left = Position::REAR_LEFT
        | Position::SIDE_LEFT
        | Position::TOP_FRONT_LEFT
        | Position::TOP_REAR_LEFT
        | Position::TOP_SIDE_LEFT
        | Position::BOTTOM_FRONT_LEFT;
    let around_right = Position::REAR_RIGHT
        | Position::SIDE_RIGHT
        | Position::TOP_FRONT_RIGHT
        | Position::TOP_REAR_RIGHT
        | Position::TOP_SIDE_RIGHT
        | Position::BOTTOM_FRONT_RIGHT;
    if left.contains(position) {
        (1.0, 0.0)
    } else if right.contains(position) {
        (0.0, 1.0)
    } else if around_left.contains(position) {
        (ASIDE, 0.0)
    } else if around_right.contains(position) {
        (0.0, ASIDE)
    } else if (Position::LFE1 | Position::LFE2).contains(position) {
        (0.0, 0.0) // only subwoofers make anything of it
    } else {
        (ASIDE, ASIDE)
    }
}

/// Bring any number of channels to two.
fn to_stereo(all: &[f32], channels: &Channels, out: &mut Vec<f32>) {
    let count = channels.count();
    match count {
        0 => {}
        1 => out.extend(all.iter().flat_map(|s| [*s, *s])),
        2 => out.extend_from_slice(all),
        _ => {
            let mut shares: Vec<(f32, f32)> = match channels {
                Channels::Positioned(positions) => positions.iter().map(share).collect(),
                _ => Vec::new(),
            };
            // Of the others nothing is known, but that the first two are what matters.
            if shares.len() != count {
                shares = vec![(0.0, 0.0); count];
                shares[..2].copy_from_slice(&[(1.0, 0.0), (0.0, 1.0)]);
            }
            let whole = |side: fn(&(f32, f32)) -> f32| shares.iter().map(side).sum::<f32>();
            let loudest = whole(|s| s.0).max(whole(|s| s.1)).max(1.0);
            for frame in all.chunks_exact(count) {
                let mut both = [0.0; 2];
                for (s, (left, right)) in frame.iter().zip(&shares) {
                    both[0] += s * left;
                    both[1] += s * right;
                }
                out.extend(both.map(|s| s / loudest));
            }
        }
    }
}

/// Where packets come from.
enum Source {
    Reader {
        path: PathBuf,
        reader: Box<dyn FormatReader>,
        track: u32,
        base: TimeBase,
        /// Whether it knows how to jump.
        jumps: bool,
    },
    /// A file whose tables were read here, which goes for those in pieces too.
    Table {
        file: File,
        track: Track,
        next: usize,
    },
}

/// The sound of a file.
pub struct Tune {
    source: Source,
    codec: Codec,
    /// Which part of it is played.
    span: Span,
    /// Brings it to our samples per second, from this many.
    resampler: Option<(u32, Resampler)>,
    /// The moment, in seconds, of the next sample to give; the first packet after a
    /// jump is cut there, and what follows comes right after.
    at: f64,
    joined: bool,
    /// Silent samples to give first.
    silence: usize,
    /// Sound that comes after that silence.
    held: Vec<f32>,
    unreadable: usize,
    over: bool,
    length: Option<Duration>,
}

impl std::fmt::Debug for Tune {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tune")
            .field("codec", &self.codec)
            .field("span", &self.span)
            .field("at", &self.at)
            .field("over", &self.over)
            .finish_non_exhaustive()
    }
}

fn read(path: &Path) -> Result<Box<dyn FormatReader>, MediaError> {
    let source = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
    let limits = MetadataOptions::default()
        .limit_visual_bytes(Limit::Maximum(COVER))
        .limit_tag_bytes(Limit::Maximum(TITLE));
    let probe = symphonia::default::get_probe();
    let reader = probe.probe(&Hint::new(), source, Default::default(), limits);
    reader.map_err(|e| match e {
        Error::IoError(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => e.into(),
        _ => MediaError::Unsupported(UNKNOWN),
    })
}

fn seconds(base: TimeBase, units: i64) -> f64 {
    units as f64 * f64::from(base.numer.get()) / f64::from(base.denom.get())
}

/// What was found in a file.
#[derive(Debug)]
pub struct Contents {
    /// Its sound, `None` if it has none, or why it cannot be heard.
    pub tune: Result<Option<Tune>, MediaError>,
    /// What it says of itself.
    pub tags: Tags,
    /// What its film is compressed with, if it has one.
    pub film: Option<&'static str>,
}

impl Contents {
    /// Look into this file. For an MP4 file, `known` is what is known of its sound.
    ///
    /// # Errors
    /// [`MediaError::Unsupported`] if it takes something else to read it.
    pub fn read(path: &Path, known: Option<Track>) -> Result<Self, MediaError> {
        let mut reader = match read(path) {
            Ok(reader) => reader,
            // Something in the film can be too much for it, and does not matter here.
            Err(e) => match known.and_then(|k| Some((k.descriptions.first()?.clone(), k))) {
                Some((settings, known)) if !known.samples.is_empty() => {
                    let mut params = AudioCodecParameters::new();
                    params.for_codec(ids::CODEC_ID_AAC);
                    params.with_extra_data(settings.into());
                    let codec = Codec::new(&params)?;
                    let tune = Tune::listed(File::open(path)?, codec, known);
                    return Ok(Self {
                        tune: Ok(Some(tune)),
                        tags: Tags::default(),
                        film: None,
                    });
                }
                _ => return Err(e),
            },
        };
        let tags = read_tags(&mut *reader);
        let film = reader.first_track(TrackType::Video);
        let film = film.map(|t| match &t.codec_params {
            Some(CodecParameters::Video(params)) => film_codec_name(params.codec),
            _ => UNKNOWN,
        });
        let tune = Tune::open(path, reader, known);
        Ok(Self { tune, tags, film })
    }
}

impl Tune {
    fn open(
        path: &Path,
        reader: Box<dyn FormatReader>,
        known: Option<Track>,
    ) -> Result<Option<Self>, MediaError> {
        let same = |id: u32| known.as_ref().is_some_and(|k| k.id == id);
        let track = reader.tracks().iter().find(|t| same(t.id));
        let Some(track) = track.or_else(|| reader.default_track(TrackType::Audio)) else {
            return Ok(None);
        };
        let Some(CodecParameters::Audio(params)) = &track.codec_params else {
            let codec = known.map_or([0; 4], |k| k.codec);
            return Err(MediaError::Unsupported(match &codec {
                b"ac-3" | b"ec-3" | b"ac-4" => "Dolby",
                b"samr" | b"sawb" => "AMR",
                [b'd', b't', b's', _] => "DTS",
                _ => UNKNOWN,
            }));
        };
        let codec = Codec::new(params)?;
        if let Some(listed) = known.clone().filter(|k| !k.samples.is_empty()) {
            return Ok(Some(Self::listed(File::open(path)?, codec, listed)));
        }
        let base = track
            .time_base
            .or_else(|| TimeBase::try_from_recip(params.sample_rate?))
            .ok_or(MediaError::Unsupported(UNKNOWN))?;
        let lasts = |base: TimeBase, lasts: Option<Units>| {
            let lasts = base.calc_duration(lasts?)?.as_secs_f64();
            Duration::try_from_secs_f64(lasts).ok()
        };
        let (mut span, mut length) = (Span::default(), lasts(base, track.duration));
        let whole = reader.media_info();
        if let (None, Some(base)) = (length, whole.time_base) {
            length = lasts(base, whole.duration);
        }
        if let Some(known) = known {
            span = known.span;
            length = Some(mp4::time(known.end.unsigned_abs(), known.scale));
        } else if matches!(codec, Codec::Opus { .. }) && reader.format_info().short_name == "ogg" {
            // There, it begins with a run-up that is counted but not to be heard.
            span.begin = mp4::time(track.delay.unwrap_or(0).into(), SAMPLE_RATE);
            length = length.map(|l| l.saturating_sub(span.begin));
        }
        let source = Source::Reader {
            path: path.to_path_buf(),
            track: track.id,
            base,
            // It gets lost in sounds that come in blocks.
            jumps: params.frames_per_block.is_none_or(|n| n <= 1),
            reader,
        };
        Ok(Some(Self::new(source, codec, span, length)))
    }

    /// The sound of a file whose packets are listed in `track`.
    fn listed(file: File, codec: Codec, track: Track) -> Self {
        let length = mp4::time(track.end.unsigned_abs(), track.scale);
        let span = track.span;
        let source = Source::Table {
            file,
            track,
            next: 0,
        };
        Self::new(source, codec, span, Some(length))
    }

    fn new(source: Source, codec: Codec, span: Span, length: Option<Duration>) -> Self {
        Self {
            source,
            codec,
            span,
            resampler: None,
            at: 0.0,
            joined: false,
            silence: 0,
            held: Vec::new(),
            unreadable: 0,
            over: false,
            length: length.filter(|l| !l.is_zero()),
        }
    }

    /// Seconds between the beginning of the track and what is heard at 0.
    fn shift(&self) -> f64 {
        self.span.begin.as_secs_f64() - self.span.delay.as_secs_f64()
    }

    /// Take in what a packet gives, with the moment it is heard at.
    fn place(&mut self, sound: Vec<f32>, rate: u32, start: f64) {
        let mut sound = sound;
        let lasts = |samples: usize| (samples / 2) as f64 / f64::from(rate);
        if !self.joined || (start - self.at).abs() > GAP {
            // Cut what comes before what is wanted; wait for what comes after.
            let early = ((self.at - start) * f64::from(rate)).round();
            if early >= (sound.len() / 2) as f64 {
                return;
            }
            if early > 0.0 {
                sound.drain(..early as usize * 2);
            } else {
                let wait = (start - self.at).min(24.0 * 3600.0);
                self.silence = (wait * f64::from(SAMPLE_RATE)).round() as usize * 2;
                self.at += wait;
            }
            self.joined = true;
        }
        if let Some(lasts) = self.span.lasts {
            let left = (self.span.delay + lasts).as_secs_f64() - self.at;
            let left = (left.max(0.0) * f64::from(rate)).round() as usize * 2;
            if sound.len() >= left {
                sound.truncate(left);
                self.over = true;
            }
        }
        self.at += lasts(sound.len());
        if rate == SAMPLE_RATE {
            self.held.append(&mut sound);
            return;
        }
        let resampler = match &mut self.resampler {
            Some((from, resampler)) if *from == rate => resampler,
            other => &mut other.insert((rate, Resampler::new(rate, SAMPLE_RATE, 2))).1,
        };
        resampler.push(&sound, &mut self.held);
    }

    /// The next packet, when it is heard, and for how long. `None` at the end.
    fn packet(&mut self) -> Result<Option<(Packet, f64, f64)>, Error> {
        let shift = self.shift();
        match &mut self.source {
            Source::Reader {
                reader,
                track,
                base,
                ..
            } => loop {
                let packet = match reader.next_packet() {
                    Ok(Some(packet)) => packet,
                    // Where a file is cut short, it is over.
                    Ok(None) | Err(Error::IoError(_) | Error::ResetRequired) => return Ok(None),
                    Err(e) => return Err(e),
                };
                if packet.track_id == *track {
                    let at = packet.pts.get();
                    let at = at.saturating_add_unsigned(packet.trim_start.get());
                    let lasts = packet.dur.get().cast_signed();
                    let [at, lasts] = [at, lasts].map(|t| seconds(*base, t));
                    return Ok(Some((packet, at - shift, lasts)));
                }
            },
            Source::Table { file, track, next } => {
                let samples = &track.samples[*next..];
                let Some((sample, after)) = samples.split_first() else {
                    return Ok(None);
                };
                *next += 1;
                let mut data = Vec::new();
                file.seek(SeekFrom::Start(sample.offset))?;
                file.take(sample.size.into()).read_to_end(&mut data)?;
                if data.len() < sample.size as usize {
                    return Ok(None);
                }
                let scale = f64::from(track.scale);
                let end = after.first().map_or(track.end, |s| s.at);
                let lasts = end.saturating_sub(sample.at) as f64 / scale;
                let nothing = (Timestamp::ZERO, Units::ZERO);
                let packet = Packet::new(track.id, nothing.0, nothing.1, data);
                Ok(Some((packet, sample.at as f64 / scale, lasts)))
            }
        }
    }

    /// Read the next packet. `false` at the end.
    fn advance(&mut self) -> Result<bool, MediaError> {
        let mut sound = Vec::new();
        match self.packet() {
            Ok(None) => return Ok(false),
            Ok(Some((packet, at, lasts))) => match self.codec.decode(&packet, &mut sound) {
                Some(rate) if RATES.contains(&rate) => {
                    self.unreadable = 0;
                    self.place(sound, rate, at);
                }
                Some(_) => return Err(MediaError::Unsupported(UNKNOWN)),
                None => {
                    // As long as it would have been, so that what follows is on time.
                    let frames = (lasts.clamp(0.0, 1.0) * f64::from(SAMPLE_RATE)) as usize;
                    self.place(vec![0.0; frames * 2], SAMPLE_RATE, at);
                    self.unreadable += 1;
                }
            },
            Err(e) => {
                tracing::debug!("son abîmé : {e}");
                self.unreadable += 1;
            }
        }
        if self.unreadable > HOPELESS {
            return Err(MediaError::Decode("son abîmé".into()));
        }
        Ok(true)
    }
}

impl Music for Tune {
    fn next(&mut self, out: &mut Vec<f32>) -> Result<bool, MediaError> {
        while self.silence == 0 && self.held.is_empty() {
            if self.over || !self.advance()? {
                self.over = true;
                if self.held.is_empty() {
                    return Ok(false);
                }
            }
        }
        if self.silence > 0 {
            let now = self.silence.min(SAMPLE_RATE as usize);
            self.silence -= now;
            out.resize(out.len() + now, 0.0);
            return Ok(true);
        }
        out.append(&mut self.held);
        Ok(true)
    }

    fn seek(&mut self, to: Duration) -> Result<(), MediaError> {
        self.at = to.as_secs_f64();
        self.joined = false;
        self.silence = 0;
        self.held.clear();
        self.resampler = None;
        self.unreadable = 0;
        self.over = false;
        self.codec.reset();
        let wanted = self.at - RUN_UP.as_secs_f64();
        let shift = self.shift();
        match &mut self.source {
            Source::Table { track, next, .. } => {
                let wanted = (wanted * f64::from(track.scale)) as i64;
                *next = track.samples.partition_point(|s| s.at < wanted);
                *next = next.saturating_sub(1);
            }
            Source::Reader {
                path,
                reader,
                track,
                jumps,
                ..
            } => {
                let time = Time::try_from_secs_f64((wanted + shift).max(0.0));
                let to = SeekTo::Time {
                    time: time.unwrap_or(Time::ZERO),
                    track_id: Some(*track),
                };
                let beyond = self.length.is_none_or(|l| l.as_secs_f64() <= self.at);
                let jumped = match reader.seek(SeekMode::Accurate, to) {
                    _ if !*jumps => false,
                    Ok(_) => true,
                    Err(Error::SeekError(SeekErrorKind::OutOfRange)) if beyond => {
                        self.over = true;
                        true
                    }
                    Err(e) => {
                        tracing::debug!("pas de saut dans ce fichier : {e}");
                        false
                    }
                };
                if !jumped {
                    // From the beginning then: what comes before is left out.
                    *reader = read(path)?;
                }
            }
        }
        Ok(())
    }

    fn length(&self) -> Option<Duration> {
        self.length
    }
}

/// Read what a file says of itself.
fn read_tags(reader: &mut dyn FormatReader) -> Tags {
    let mut tags = Tags::default();
    let mut log = reader.metadata();
    let Some(latest) = log.skip_to_latest() else {
        return tags;
    };
    for tag in &latest.media.tags {
        let (kept, text) = match &tag.std {
            Some(StandardTag::TrackTitle(title)) => (&mut tags.title, title),
            Some(StandardTag::Artist(artist)) => (&mut tags.artist, artist),
            _ => continue,
        };
        let text = text.trim();
        if kept.is_none() && !text.is_empty() {
            *kept = Some(text.to_string());
        }
    }
    let covers = &latest.media.visuals;
    tags.cover = covers.first().map(|v| v.data.to_vec());
    tags
}

/// What people call the codec of a film.
fn film_codec_name(codec: VideoCodecId) -> &'static str {
    match codec {
        films::CODEC_ID_H264 => "H.264",
        films::CODEC_ID_HEVC => "HEVC (H.265)",
        films::CODEC_ID_AV1 => "AV1",
        films::CODEC_ID_VP8 => "VP8",
        films::CODEC_ID_VP9 => "VP9",
        films::CODEC_ID_THEORA => "Theora",
        films::CODEC_ID_MPEG1 | films::CODEC_ID_MPEG2 | films::CODEC_ID_MPEG4 => "MPEG",
        _ => UNKNOWN,
    }
}

/// What people call the codec of a sound.
fn codec_name(codec: AudioCodecId) -> &'static str {
    match codec {
        ids::CODEC_ID_AAC => "HE-AAC ou AAC à plus de deux voies",
        ids::CODEC_ID_AC3 | ids::CODEC_ID_EAC3 | ids::CODEC_ID_TRUEHD => "Dolby",
        ids::CODEC_ID_DCA => "DTS",
        ids::CODEC_ID_WMA => "Windows Media",
        ids::CODEC_ID_SPEEX => "Speex",
        ids::CODEC_ID_OPUS => "Opus à plus de deux voies",
        ids::CODEC_ID_VORBIS => "Vorbis à plus de deux voies",
        _ => UNKNOWN,
    }
}
