//! H.264, rented from OpenH264 (docs/DECISIONS.md, ADR-0035).
//!
//! What is decoded comes from other people. OpenH264 is recent and fuzzed by its
//! authors, but it sets aside memory according to what the stream announces: so
//! [`Decoder`] reads the announced size first, and refuses unreasonable ones.

use std::fmt::Debug;
use std::time::Duration;

use openh264::decoder::{DecoderConfig, Flush};
use openh264::encoder::{BitRate, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType};
use openh264::formats::{YUVSlices, YUVSource};
use openh264::OpenH264API;

use super::{Sequence, Yuv, YuvView};
use crate::MediaError;

/// What a picture shows, which decides how best to compress it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Footage {
    /// People, in a moving picture with grain.
    Camera,
    /// Text and flat colours, mostly still.
    Screen,
}

/// A compressed picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coded {
    /// The bitstream.
    pub data: Vec<u8>,
    /// Whether it can be decoded without any picture before it.
    pub key: bool,
}

/// Compresses the pictures of one film.
pub struct Encoder {
    inner: openh264::encoder::Encoder,
    /// Bits per second wanted now, and those the encoder starts with whenever the
    /// size changes.
    rate: u32,
    first_rate: u32,
    size: Option<(u32, u32)>,
    key_wanted: bool,
}

impl std::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encoder")
            .field("rate", &self.rate)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

fn failed(e: impl std::fmt::Display) -> MediaError {
    MediaError::Decode(format!("H.264 : {e}"))
}

impl Encoder {
    /// An encoder that aims at `kbps` kilobits per second, given at most `fps`
    /// pictures per second. That rate can be lowered later, not exceeded.
    ///
    /// # Errors
    /// If the codec refuses to start.
    pub fn new(footage: Footage, kbps: u32, fps: u32) -> Result<Self, MediaError> {
        let rate = kbps.max(1) * 1000;
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(rate))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            .skip_frames(true);
        let config = match footage {
            Footage::Camera => config
                .usage_type(UsageType::CameraVideoRealTime)
                .num_threads(1),
            // Those two do not exist for screens; asking for them makes the codec
            // complain in the middle of the terminal.
            Footage::Screen => config
                .usage_type(UsageType::ScreenContentRealTime)
                .adaptive_quantization(false)
                .background_detection(false),
        };
        let inner = openh264::encoder::Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(failed)?;
        Ok(Self {
            inner,
            rate,
            first_rate: rate,
            size: None,
            key_wanted: false,
        })
    }

    /// Compress the next picture, taken `at` some time after the first. `None`
    /// when it is skipped to stay within the rate.
    ///
    /// # Errors
    /// If the codec fails.
    pub fn encode(&mut self, picture: &Yuv, at: Duration) -> Result<Option<Coded>, MediaError> {
        let size = (picture.width(), picture.height());
        // The very first one is such a picture anyway.
        if std::mem::take(&mut self.key_wanted) && self.size.is_some() {
            self.inner.force_intra_frame();
        }
        let view = picture.view();
        let [(y, ys), (u, us), (v, vs)] = view.planes;
        let source = YUVSlices::new((y, u, v), (size.0 as usize, size.1 as usize), (ys, us, vs));
        let at = openh264::Timestamp::from_millis(at.as_millis() as u64);
        let stream = self.inner.encode_at(&source, at).map_err(failed)?;
        let key = matches!(stream.frame_type(), FrameType::IDR | FrameType::I);
        let data = stream.to_vec();
        if self.size.replace(size) != Some(size) && self.rate != self.first_rate {
            self.apply_rate();
        }
        Ok((!data.is_empty()).then_some(Coded { data, key }))
    }

    /// Make the next picture one that depends on no other.
    pub fn want_key(&mut self) {
        self.key_wanted = true;
    }

    /// Change the rate aimed at, in kilobits per second.
    pub fn set_rate(&mut self, kbps: u32) {
        let rate = (kbps.max(1) * 1000).min(self.first_rate);
        if self.rate != rate {
            self.rate = rate;
            if self.size.is_some() {
                self.apply_rate();
            }
        }
    }

    #[allow(unsafe_code)]
    fn apply_rate(&mut self) {
        let mut wanted = openh264_sys2::SBitrateInfo {
            iLayer: openh264_sys2::SPATIAL_LAYER_ALL,
            iBitrate: self.rate.cast_signed(),
        };
        // SAFETY: the encoder is initialised, as a picture went through it. This
        // option takes a pointer to a structure of that very type, read during the
        // call only, and concerns nothing the wrapper keeps track of.
        let result = unsafe {
            self.inner.raw_api().set_option(
                openh264_sys2::ENCODER_OPTION_BITRATE,
                (&raw mut wanted).cast(),
            )
        };
        if result != 0 {
            tracing::warn!("débit vidéo refusé par le codec : {result}");
        }
    }
}

/// Decompresses the pictures of one film.
pub struct Decoder {
    inner: openh264::decoder::Decoder,
    /// Largest picture accepted, in pixels.
    largest: u32,
}

impl std::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoder").finish_non_exhaustive()
    }
}

impl Decoder {
    /// A decoder for pictures of at most `largest` pixels.
    ///
    /// # Errors
    /// If the codec refuses to start.
    pub fn new(largest: u32) -> Result<Self, MediaError> {
        let inner = openh264::decoder::Decoder::new().map_err(failed)?;
        Ok(Self { inner, largest })
    }

    /// Decompress the next picture. `None` if there is none to show yet.
    ///
    /// # Errors
    /// If the stream is damaged or its pictures too large. Nothing after it can be
    /// trusted until one that depends on no other.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Decoded<'_>>, MediaError> {
        check(data, self.largest)?;
        let Some(picture) = self.inner.decode(data).map_err(failed)?.map(Decoded) else {
            return Ok(None);
        };
        if picture.view().is_sound() {
            Ok(Some(picture))
        } else {
            Err(MediaError::Decode("image H.264 incomplète".into()))
        }
    }
}

/// Refuse pictures of more than `largest` pixels before anything is set aside for
/// them.
fn check(data: &[u8], largest: u32) -> Result<(), MediaError> {
    if announced(data).any(|size| size.is_none_or(|pixels| pixels > largest)) {
        return Err(MediaError::Decode("image trop grande ou illisible".into()));
    }
    Ok(())
}

/// Decompresses the pictures of a file. There, unlike in a call, some come before
/// others that are shown first: they are given back in the order they are shown.
pub struct OrderedDecoder {
    inner: openh264::decoder::Decoder,
    largest: u32,
}

impl std::fmt::Debug for OrderedDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrderedDecoder").finish_non_exhaustive()
    }
}

impl OrderedDecoder {
    /// A decoder for pictures of at most `largest` pixels.
    ///
    /// # Errors
    /// If the codec refuses to start.
    pub fn new(largest: u32) -> Result<Self, MediaError> {
        let config = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
        let api = OpenH264API::from_source();
        let inner = openh264::decoder::Decoder::with_api_config(api, config).map_err(failed)?;
        Ok(Self { inner, largest })
    }

    /// Take in what comes next: a picture shown at `at`, or what those to come have
    /// in common. Gives back the next picture to show and its time, if it is ready.
    ///
    /// # Errors
    /// If it is damaged, or its pictures too large. Nothing after it can be trusted
    /// until one that stands alone.
    #[allow(unsafe_code)]
    pub fn push(&mut self, data: &[u8], at: i64) -> Result<Option<(i64, YuvView<'_>)>, MediaError> {
        check(data, self.largest)?;
        let size = i32::try_from(data.len()).map_err(failed)?;
        let mut planes = [std::ptr::null_mut::<u8>(); 3];
        let mut about = openh264_sys2::SBufferInfo {
            uiInBsTimeStamp: at.cast_unsigned(),
            ..Default::default()
        };
        // SAFETY: the decoder is initialised as long as `inner` lives. It reads `size`
        // bytes of `data` during the call only, and writes three pointers in `planes`
        // and what goes with them in `about`, both of the types it expects.
        let state = unsafe {
            self.inner.raw_api().decode_frame_no_delay(
                data.as_ptr(),
                size,
                (&raw mut planes).cast(),
                &raw mut about,
            )
        };
        if state != 0 {
            return Err(failed(format_args!("image abîmée ({state:#x})")));
        }
        if about.iBufferStatus != 1 || planes.iter().any(|p| p.is_null()) {
            return Ok(None);
        }
        // SAFETY: this is the only form that union has, and it was written above.
        let frame = unsafe { about.UsrData.sSystemBuffer };
        let side = |n: i32| u32::try_from(n).ok().filter(|n| *n > 0);
        let (Some(width), Some(height)) = (side(frame.iWidth), side(frame.iHeight)) else {
            return Ok(None);
        };
        let [Some(ys), Some(colours)] = frame.iStride.map(side) else {
            return Ok(None);
        };
        let half = (width.div_ceil(2), height.div_ceil(2));
        if ys < width || colours < half.0 {
            return Ok(None);
        }
        let plane = |i: usize, stride: u32, (width, height): (u32, u32)| {
            let len = stride as usize * (height as usize - 1) + width as usize;
            // SAFETY: the decoder just said that a picture is ready: each of its
            // planes, none of which is null, has `height` rows of `width` bytes, whose
            // beginnings are `stride` bytes apart. They are its own memory, left alone
            // until it is called again: `self` is borrowed for as long as they are.
            (
                unsafe { std::slice::from_raw_parts(planes[i], len) },
                stride as usize,
            )
        };
        let view = YuvView {
            width,
            height,
            planes: [
                plane(0, ys, (width, height)),
                plane(1, colours, half),
                plane(2, colours, half),
            ],
        };
        Ok(Some((about.uiOutYuvTimeStamp.cast_signed(), view)))
    }

    /// Nothing comes after: `show` the pictures that are left. The decoder must not be
    /// used again: it does not take back the memory of those.
    pub fn finish(mut self, mut show: impl FnMut(i64, &YuvView<'_>)) {
        for picture in self.inner.flush_remaining().unwrap_or_default() {
            let at = picture.timestamp().as_millis().cast_signed();
            let picture = Decoded(picture);
            if picture.view().is_sound() {
                show(at, &picture.view());
            }
        }
    }
}

/// A picture, in the decoder's own memory.
pub struct Decoded<'a>(openh264::decoder::DecodedYUV<'a>);

impl std::fmt::Debug for Decoded<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.view().fmt(f)
    }
}

impl Decoded<'_> {
    /// Its planes.
    #[must_use]
    pub fn view(&self) -> YuvView<'_> {
        let (width, height) = self.0.dimensions();
        let (ys, us, vs) = self.0.strides();
        YuvView {
            width: width as u32,
            height: height as u32,
            planes: [(self.0.y(), ys), (self.0.u(), us), (self.0.v(), vs)],
        }
    }
}

/// How many pixels the pictures of a stream have, each time it says; `None` when
/// what it says makes no sense.
fn announced(data: &[u8]) -> impl Iterator<Item = Option<u32>> + '_ {
    const DESCRIBES_SEQUENCE: u8 = 7;
    const DESCRIBES_SUBSET: u8 = 15;
    openh264::nal_units(data).filter_map(|unit| {
        let start = unit.iter().position(|b| *b == 1)? + 1;
        let (header, body) = unit.get(start..)?.split_first()?;
        match header & 0x1F {
            DESCRIBES_SEQUENCE => Some(Sequence::read(body).map(|s| s.pixels)),
            // For streams in several layers, which nobody here makes.
            DESCRIBES_SUBSET => Some(None),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::super::pattern::Pattern;
    use super::super::Matrix;
    use super::*;

    const HD: u32 = 1920 * 1088;

    fn at(i: u32, fps: u32) -> Duration {
        Duration::from_millis(u64::from(i * 1000 / fps))
    }

    #[test]
    fn a_film_survives_compression() {
        for footage in [Footage::Camera, Footage::Screen] {
            let mut encoder = Encoder::new(footage, 1500, 15).unwrap();
            let mut decoder = Decoder::new(HD).unwrap();
            let mut film = Pattern::new(640, 360);
            let (mut bytes, mut shown) = (0, 0);
            for i in 0..45 {
                let picture = film.next();
                let Some(coded) = encoder.encode(&picture, at(i, 15)).unwrap() else {
                    continue;
                };
                assert_eq!(coded.key, i == 0, "{footage:?} {i}");
                bytes += coded.data.len();
                let seen = decoder.decode(&coded.data).unwrap().unwrap();
                let seen = seen.view();
                assert_eq!((seen.width, seen.height), (640, 360));
                let [a, b] = [seen, picture.view()].map(|v| v.to_rgb(64, 36, Matrix::Bt601));
                let gap: u32 = a
                    .iter()
                    .zip(&b)
                    .map(|(a, b)| u32::from(a.abs_diff(*b)))
                    .sum();
                assert!(gap / (a.len() as u32) < 6, "{footage:?} {i}: {gap}");
                shown += 1;
            }
            assert!(shown > 30, "{footage:?}: {shown} pictures");
            assert!(bytes < 1500 * 1000 / 8 * 5, "{footage:?}: {bytes} bytes");
        }
    }

    #[test]
    fn a_picture_that_stands_alone_comes_on_demand_and_with_a_new_size() {
        let mut encoder = Encoder::new(Footage::Camera, 800, 15).unwrap();
        encoder.want_key(); // before anything: it is one anyway
        let mut keys = Vec::new();
        let mut decoder = Decoder::new(HD).unwrap();
        for i in 0..30 {
            if i == 10 {
                encoder.want_key();
            }
            let size = if i < 20 { (320, 180) } else { (640, 360) };
            let picture = Pattern::new(size.0, size.1).at(i);
            if let Some(coded) = encoder.encode(&picture, at(i, 15)).unwrap() {
                if coded.key {
                    keys.push(i);
                    // Someone who just arrived can start from here.
                    decoder = Decoder::new(HD).unwrap();
                }
                let seen = decoder.decode(&coded.data).unwrap().unwrap();
                assert_eq!((seen.view().width, seen.view().height), size);
            }
        }
        assert_eq!(keys, [0, 10, 20]);
    }

    #[test]
    fn the_rate_follows_what_the_network_takes() {
        let mut encoder = Encoder::new(Footage::Camera, 1000, 15).unwrap();
        let mut film = Pattern::grainy(640, 360);
        let mut second = |encoder: &mut Encoder, from: u32| -> usize {
            (from..from + 60)
                .filter_map(|i| encoder.encode(&film.next(), at(i, 15)).unwrap())
                .map(|c| c.data.len())
                .sum()
        };
        second(&mut encoder, 0);
        let before = second(&mut encoder, 60);
        encoder.set_rate(250);
        second(&mut encoder, 120);
        let after = second(&mut encoder, 180);
        encoder.set_rate(1000);
        second(&mut encoder, 240);
        let again = second(&mut encoder, 300);
        assert!(after * 2 < before, "{before} then {after}");
        assert!(after * 2 < again, "{after} then {again}");
    }

    #[test]
    fn unreasonable_or_damaged_streams_are_refused() {
        let coded = |w, h| {
            Encoder::new(Footage::Camera, 500, 15)
                .unwrap()
                .encode(&Yuv::plain(w, h, [90, 90, 90]), Duration::ZERO)
                .unwrap()
                .unwrap()
                .data
        };
        let good = coded(640, 360);
        assert_eq!(announced(&good).collect::<Vec<_>>(), [Some(640 * 368)]);
        assert!(Decoder::new(640 * 368).unwrap().decode(&good).is_ok());
        assert!(Decoder::new(320 * 192).unwrap().decode(&good).is_err());
        let huge = coded(3840, 2160);
        assert!(Decoder::new(HD).unwrap().decode(&huge).is_err());
        // Cut short, or without what comes first.
        for cut in 5..24 {
            let _ = Decoder::new(HD).unwrap().decode(&good[..cut]);
        }
        assert!(!matches!(
            Decoder::new(HD).unwrap().decode(&good[40..]),
            Ok(Some(_))
        ));
    }
}
