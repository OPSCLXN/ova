//! Cameras on Linux, through Video4Linux (docs/DECISIONS.md, ADR-0036).

use std::path::PathBuf;
use std::time::Duration;

use edgefirst_v4l2::device::{self, Fraction, FrameIntervals, FrameSizes, Size, SizeRange};
use edgefirst_v4l2::queue::{BufType, Dequeued, Mapping, Memory, Plane, Queue};
use edgefirst_v4l2::uapi::{
    v4l2_format, v4l2_pix_format, V4L2_CAP_VIDEO_CAPTURE, V4L2_FIELD_NONE, V4L2_PIX_FMT_MJPEG,
    V4L2_PIX_FMT_NV12, V4L2_PIX_FMT_RGB24, V4L2_PIX_FMT_YUYV,
};
use edgefirst_v4l2::{Error, ErrorKind};

use super::mode::{show, Coding, Mode};
use super::{Film, Wish};
use crate::video::{Layout, Raw};
use crate::{Device, MediaError};

const KIND: BufType = BufType::VideoCapture;

/// Pictures the camera may prepare ahead.
const AHEAD: u32 = 4;

/// The ways of writing pictures that are understood.
const CODINGS: [(u32, Coding); 4] = [
    (V4L2_PIX_FMT_YUYV, Coding::Plain(Layout::Yuyv)),
    (V4L2_PIX_FMT_NV12, Coding::Plain(Layout::Nv12)),
    (V4L2_PIX_FMT_MJPEG, Coding::Jpeg),
    (V4L2_PIX_FMT_RGB24, Coding::Plain(Layout::Rgb)),
];

/// A way for a camera to work, as the system calls it.
#[derive(Debug, Clone, Copy)]
struct Way {
    mode: Mode,
    format: u32,
    interval: Option<Fraction>,
}

fn explain(e: &Error) -> MediaError {
    MediaError::Device(match e.kind() {
        ErrorKind::Disconnected => "la caméra a été débranchée".into(),
        ErrorKind::Busy => "un autre programme utilise déjà cette caméra".into(),
        ErrorKind::PermissionDenied => {
            "accès refusé à la caméra : votre compte doit être dans le groupe « video »".into()
        }
        _ => format!("la caméra ne répond pas comme prévu ({e})"),
    })
}

/// A camera's node in the system.
struct Found {
    path: PathBuf,
    name: String,
    id: String,
}

/// Everything that films, in the system's order.
fn find() -> Result<Vec<Found>, MediaError> {
    // Without a camera there may not even be a folder to look into.
    let nodes = device::enumerate().unwrap_or_default();
    let mut refused = None;
    let mut found: Vec<Found> = Vec::new();
    for node in nodes {
        let node = match node
            .capabilities
            .and_then(|_| device::Device::open(&node.path))
        {
            Ok(node) => node,
            Err(e) => {
                refused.get_or_insert(e);
                continue;
            }
        };
        let about = node.capabilities();
        let films = about.effective() & V4L2_CAP_VIDEO_CAPTURE != 0 && about.has_streaming();
        // A camera often has other nodes, which give no picture, or an infrared one.
        let formats = node.formats(KIND).unwrap_or_default();
        let known = formats
            .iter()
            .any(|f| CODINGS.iter().any(|c| c.0 == f.fourcc));
        if !films || !known {
            continue;
        }
        let mut name = tidy(&about.card);
        let same = found.iter().filter(|f| f.name.starts_with(&name)).count();
        if same > 0 {
            name = format!("{name} ({})", same + 1);
        }
        found.push(Found {
            path: node.path().to_path_buf(),
            id: format!("{} · {}", about.card, about.bus_info),
            name,
        });
    }
    match refused.filter(|_| found.is_empty()) {
        Some(e) => Err(explain(&e)),
        None => Ok(found),
    }
}

/// Drivers often say a name twice: `Webcam HD: Webcam HD`.
fn tidy(card: &str) -> String {
    let name = card.split_once(':').map_or(card, |(name, _)| name);
    let name = name.replace('_', " ");
    if name.trim().is_empty() {
        "Caméra".into()
    } else {
        name.trim().into()
    }
}

pub fn cameras() -> Result<Vec<Device>, MediaError> {
    let found = find()?.into_iter();
    Ok(found
        .map(|f| Device {
            id: f.id,
            name: f.name,
        })
        .collect())
}

/// Every way a camera can work that comes near what is wanted.
fn ways(node: &device::Device, wish: Wish) -> Vec<Way> {
    let mut ways = Vec::new();
    for format in node.formats(KIND).unwrap_or_default() {
        let Some((_, coding)) = CODINGS.iter().find(|c| c.0 == format.fourcc) else {
            continue;
        };
        let wanted = Size {
            width: wish.size.0,
            height: wish.size.1,
        };
        let sizes = match node.frame_sizes(format.fourcc) {
            Ok(FrameSizes::Discrete(sizes)) => sizes,
            Ok(FrameSizes::Stepwise(range) | FrameSizes::Continuous(range)) => {
                vec![within(range, wanted)]
            }
            // It does not say: ask for what is wanted, and see.
            Err(_) => vec![wanted],
        };
        for size in sizes {
            let interval = node.frame_intervals(format.fourcc, size).ok();
            let interval = interval.and_then(|i| nearest(&i, wish.rate));
            ways.push(Way {
                mode: Mode {
                    coding: *coding,
                    size: (size.width, size.height),
                    rate: interval.and_then(Fraction::fps),
                },
                format: format.fourcc,
                interval,
            });
        }
    }
    ways
}

/// The size nearest to `wanted` that a range allows.
fn within(range: SizeRange, wanted: Size) -> Size {
    let side = |min: u32, max: u32, step: u32, wanted: u32| {
        let step = step.max(1);
        let steps = wanted.clamp(min, max.max(min)).saturating_sub(min) / step;
        min + steps * step
    };
    Size {
        width: side(
            range.min.width,
            range.max.width,
            range.step.width,
            wanted.width,
        ),
        height: side(
            range.min.height,
            range.max.height,
            range.step.height,
            wanted.height,
        ),
    }
}

/// The time per picture to ask for: as many pictures as wanted and hardly more, or
/// as many as there can be.
fn nearest(choices: &FrameIntervals, rate: u32) -> Option<Fraction> {
    let wanted = f64::from(rate);
    match choices {
        FrameIntervals::Discrete(all) => {
            let all = all.iter().filter_map(|f| Some((*f, f.fps()?)));
            let (enough, less): (Vec<_>, Vec<_>) = all.partition(|(_, fps)| *fps >= wanted - 0.5);
            let slowest = enough.into_iter().min_by(|a, b| a.1.total_cmp(&b.1));
            let fastest = less.into_iter().max_by(|a, b| a.1.total_cmp(&b.1));
            slowest.or(fastest).map(|(f, _)| f)
        }
        FrameIntervals::Stepwise { min, max, .. } | FrameIntervals::Continuous { min, max } => {
            let asked = Fraction::new(1, rate.max(1));
            match (min.fps(), max.fps()) {
                (Some(most), _) if most < wanted => Some(*min),
                (_, Some(least)) if least > wanted => Some(*max),
                _ => Some(asked),
            }
        }
    }
}

/// A camera at work.
struct Camera {
    queue: Queue,
    maps: Vec<Mapping>,
    coding: Coding,
    size: (u32, u32),
    stride: usize,
}

pub fn film(id: &str, wish: Wish) -> Result<Box<dyn Film>, MediaError> {
    let found = find()?;
    let chosen = if id.is_empty() {
        found.first()
    } else {
        found.iter().find(|f| f.id == id)
    };
    let Some(chosen) = chosen else {
        return Err(MediaError::Device("caméra introuvable".into()));
    };
    let node = device::Device::open(&chosen.path).map_err(|e| explain(&e))?;
    let mut ways = ways(&node, wish);
    ways.sort_by(|a, b| a.mode.distance(wish).total_cmp(&b.mode.distance(wish)));
    // The best way may be refused, for want of room on the USB bus for instance.
    let mut refusal = None;
    for way in ways.iter().take(4) {
        match start(&node, way) {
            Ok(camera) => {
                tracing::debug!("caméra {} : {way:?}", chosen.name);
                return Ok(Box::new(camera));
            }
            Err(e) => {
                let busy = matches!(e.kind(), ErrorKind::Busy | ErrorKind::Disconnected);
                refusal = Some(e);
                if busy {
                    break;
                }
            }
        }
    }
    Err(refusal.map_or_else(
        || MediaError::Device("cette caméra ne donne aucune image lisible".into()),
        |e| explain(&e),
    ))
}

/// Returns what the camera made of it.
#[allow(unsafe_code)]
fn set_format(node: &device::Device, way: &Way) -> Result<v4l2_pix_format, Error> {
    let mut format = v4l2_format {
        type_: KIND.raw(),
        ..Default::default()
    };
    // SAFETY: for formats of this kind, this is the part of the union in use, both
    // when writing and in the answer; and it is made of numbers only.
    unsafe {
        *format.pix() = v4l2_pix_format {
            width: way.mode.size.0,
            height: way.mode.size.1,
            pixelformat: way.format,
            field: V4L2_FIELD_NONE,
            ..Default::default()
        };
        node.set_format(&mut format)?;
        Ok(*format.pix())
    }
}

fn start(node: &device::Device, way: &Way) -> Result<Camera, Error> {
    let given = set_format(node, way)?;
    let coding = CODINGS.iter().find(|c| c.0 == given.pixelformat);
    let coding = coding.map_or(way.mode.coding, |c| c.1);
    if let Some(interval) = way.interval {
        // A camera that has a pace of its own keeps it.
        let _ = node.set_frame_interval(KIND, interval);
    }
    let mut queue = Queue::new(node, KIND)?;
    let count = queue.request(Memory::Mmap, AHEAD)?;
    let mut maps = Vec::new();
    for index in 0..count {
        maps.extend(queue.map(index)?);
        queue.enqueue(index, &[Plane::mmap()], None)?;
    }
    queue.stream_on()?;
    Ok(Camera {
        queue,
        maps,
        coding,
        size: (given.width, given.height),
        stride: given.bytesperline as usize,
    })
}

impl Camera {
    fn show(&self, done: &Dequeued, seen: &mut dyn FnMut(&Raw<'_>)) -> bool {
        let used = done.planes().first().map_or(0, |p| p.bytesused as usize);
        let Some(map) = self.maps.get(done.index as usize) else {
            return false;
        };
        if done.flags.is_error() || used == 0 {
            return false;
        }
        // SAFETY: the mapping is that long, and lives as long as `self`. The camera
        // only writes to it while it is queued: this buffer was just taken out, and
        // goes back after the borrow made here has ended.
        #[allow(unsafe_code)]
        let data = unsafe { std::slice::from_raw_parts(map.as_ptr(), used.min(map.len())) };
        show(self.coding, self.size, self.stride, data, seen)
    }
}

impl Film for Camera {
    fn next(
        &mut self,
        patience: Duration,
        seen: &mut dyn FnMut(&Raw<'_>),
    ) -> Result<bool, MediaError> {
        let fail = |e: Error| explain(&e);
        if !self.queue.wait(Some(patience)).map_err(fail)? {
            return Ok(false);
        }
        // Only the latest is of interest.
        let mut latest: Option<Dequeued> = None;
        while let Some(done) = self.queue.dequeue().map_err(fail)? {
            if let Some(old) = latest.replace(done) {
                let again = self.queue.enqueue(old.index, &[Plane::mmap()], None);
                again.map_err(fail)?;
            }
        }
        let Some(done) = latest else { return Ok(false) };
        let shown = self.show(&done, seen);
        let again = self.queue.enqueue(done.index, &[Plane::mmap()], None);
        again.map_err(fail)?;
        Ok(shown)
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // The light goes out now rather than when everything is unmapped.
        let _ = self.queue.stream_off();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_more_pictures_than_needed() {
        let of = |all: &[(u32, u32)], rate| {
            let all = all.iter().map(|(n, d)| Fraction::new(*n, *d)).collect();
            let chosen = nearest(&FrameIntervals::Discrete(all), rate);
            chosen.map(|f| (f.numerator, f.denominator))
        };
        let usual = [(1, 30), (1, 24), (1, 20), (1, 15), (1, 10), (0, 1)];
        assert_eq!(of(&usual, 15), Some((1, 15)));
        assert_eq!(of(&usual, 12), Some((1, 15)));
        assert_eq!(of(&usual, 60), Some((1, 30)));
        assert_eq!(of(&[(1001, 15000)], 15), Some((1001, 15000)));
        assert_eq!(of(&[], 15), None);
        let any = FrameIntervals::Continuous {
            min: Fraction::new(1, 60),
            max: Fraction::new(1, 5),
        };
        assert_eq!(nearest(&any, 15), Some(Fraction::new(1, 15)));
        assert_eq!(nearest(&any, 2), Some(Fraction::new(1, 5)));
        assert_eq!(nearest(&any, 90), Some(Fraction::new(1, 60)));
    }

    #[test]
    fn sizes_go_by_steps() {
        let range = SizeRange {
            min: Size {
                width: 48,
                height: 32,
            },
            max: Size {
                width: 1600,
                height: 1200,
            },
            step: Size {
                width: 16,
                height: 8,
            },
        };
        let at = |width, height| {
            let size = within(range, Size { width, height });
            (size.width, size.height)
        };
        assert_eq!(at(640, 360), (640, 360));
        assert_eq!(at(645, 367), (640, 360));
        assert_eq!(at(9, 9), (48, 32));
        assert_eq!(at(9000, 9000), (1600, 1200));
    }

    #[test]
    fn names_fit_for_people() {
        assert_eq!(
            tidy("Integrated_Webcam_HD: Integrate"),
            "Integrated Webcam HD"
        );
        assert_eq!(tidy("HD Pro Webcam C920"), "HD Pro Webcam C920");
        assert_eq!(tidy(""), "Caméra");
    }

    #[test]
    fn a_computer_without_camera_says_so() {
        // Whatever this computer has, asking is harmless: nothing is switched on.
        if let Ok(all) = cameras() {
            assert!(all.iter().all(|d| !d.id.is_empty() && !d.name.is_empty()));
        }
        let wish = Wish {
            size: (640, 360),
            rate: 15,
        };
        assert!(film("une caméra qui n'existe pas", wish).is_err());
    }
}
