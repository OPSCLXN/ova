//! Cameras under Windows, through Media Foundation (docs/DECISIONS.md, ADR-0036).
//!
//! A camera is waited for in a thread of its own: Windows gives no limit to that wait,
//! and whoever wants the camera off must not have to.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::transmute;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use windows::core::{s, w, Error, Interface, Result, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader,
    MFMediaType_Video, MFVideoFormat_MJPG, MFVideoFormat_NV12, MFVideoFormat_YUY2, MFSTARTUP_LITE,
    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_E_HW_MFT_FAILED_START_STREAMING,
    MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED, MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_VERSION,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use super::mode::{show, Coding, Mode};
use super::{Film, Wish};
use crate::video::{Layout, Raw};
use crate::{Device, MediaError};

/// How long to wait for a camera to be let go before taking it again.
const GOODBYE: Duration = Duration::from_secs(2);

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

/// The ways of writing pictures that are understood.
const CODINGS: [(GUID, Coding); 3] = [
    (MFVideoFormat_YUY2, Coding::Plain(Layout::Yuyv)),
    (MFVideoFormat_NV12, Coding::Plain(Layout::Nv12)),
    (MFVideoFormat_MJPG, Coding::Jpeg),
];

/// A function found by its name.
type Unknown = unsafe extern "system" fn() -> isize;
type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type Shutdown = unsafe extern "system" fn() -> HRESULT;
type MakeAttributes = unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT;
type MakeMediaType = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type ListDevices =
    unsafe extern "system" fn(*mut c_void, *mut *mut *mut c_void, *mut u32) -> HRESULT;
type MakeReader = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;

/// The entrances of Media Foundation. Some editions of Windows, the « N » ones, do
/// not have it, and a program that says it needs it would not even start there: it is
/// looked for once a camera is wanted.
struct Entrances {
    startup: Startup,
    shutdown: Shutdown,
    make_attributes: MakeAttributes,
    make_media_type: MakeMediaType,
    list_devices: ListDevices,
    make_reader: MakeReader,
}

fn entrances() -> Option<&'static Entrances> {
    static FOUND: OnceLock<Option<Entrances>> = OnceLock::new();
    let load = |library: PCWSTR, name| {
        // SAFETY: libraries of Windows itself, never unloaded.
        unsafe { GetProcAddress(LoadLibraryW(library).ok()?, name) }
    };
    let find = || {
        let (platform, files) = (w!("mfplat.dll"), w!("mfreadwrite.dll"));
        let startup = load(platform, s!("MFStartup"))?;
        let shutdown = load(platform, s!("MFShutdown"))?;
        let make_attributes = load(platform, s!("MFCreateAttributes"))?;
        let make_media_type = load(platform, s!("MFCreateMediaType"))?;
        let list_devices = load(w!("mf.dll"), s!("MFEnumDeviceSources"))?;
        let make_reader = load(files, s!("MFCreateSourceReaderFromMediaSource"))?;
        // SAFETY: each of these types is the one its function is documented with.
        unsafe {
            Some(Entrances {
                startup: transmute::<Unknown, Startup>(startup),
                shutdown: transmute::<Unknown, Shutdown>(shutdown),
                make_attributes: transmute::<Unknown, MakeAttributes>(make_attributes),
                make_media_type: transmute::<Unknown, MakeMediaType>(make_media_type),
                list_devices: transmute::<Unknown, ListDevices>(list_devices),
                make_reader: transmute::<Unknown, MakeReader>(make_reader),
            })
        }
    };
    FOUND.get_or_init(find).as_ref()
}

/// Media Foundation, at work on this thread while this lives.
struct Foundation {
    with: &'static Entrances,
    has_com: bool,
}

impl Foundation {
    fn start() -> std::result::Result<Self, MediaError> {
        let with = entrances().ok_or_else(|| {
            MediaError::Device(
                "cette édition de Windows ne sait pas se servir des caméras : installez le \
                 « Media Feature Pack »"
                    .into(),
            )
        })?;
        // SAFETY: undone when dropped, if it was done.
        unsafe {
            let com = CoInitializeEx(None, COINIT_MULTITHREADED);
            // Set up in another way by someone else, it will do too.
            if com != RPC_E_CHANGED_MODE {
                com.ok().map_err(|e| explain(&e))?;
            }
            let has_com = com != RPC_E_CHANGED_MODE;
            if let Err(e) = (with.startup)(MF_VERSION, MFSTARTUP_LITE).ok() {
                if has_com {
                    CoUninitialize();
                }
                return Err(explain(&e));
            }
            Ok(Self { with, has_com })
        }
    }

    fn attributes(&self) -> Result<IMFAttributes> {
        // SAFETY: on success, the pointer is an object that is ours.
        unsafe {
            let mut made = std::ptr::null_mut();
            (self.with.make_attributes)(&mut made, 1).ok()?;
            Ok(IMFAttributes::from_raw(made))
        }
    }

    /// Every camera, in the system's order.
    fn cameras(&self) -> Result<Vec<Found>> {
        let wanted = self.attributes()?;
        // SAFETY: on success there are `count` objects, or nothing, in memory that is
        // ours, and so are they.
        let all: Vec<IMFActivate> = unsafe {
            wanted.SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )?;
            let (mut list, mut count) = (std::ptr::null_mut::<*mut c_void>(), 0);
            (self.with.list_devices)(wanted.as_raw(), &mut list, &mut count).ok()?;
            let all = (0..count as usize)
                .filter(|_| !list.is_null())
                .filter_map(|i| Some(*list.add(i)).filter(|p| !p.is_null()))
                .map(|p| IMFActivate::from_raw(p))
                .collect();
            CoTaskMemFree(Some(list.cast()));
            all
        };
        let mut found: Vec<Found> = Vec::new();
        for activate in all {
            let of = |key| told(&activate, key);
            let id = of(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK);
            let name = of(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME);
            let mut name = name.unwrap_or_else(|| "Caméra".into());
            let same = found.iter().filter(|f| f.name.starts_with(&name)).count();
            if same > 0 {
                name = format!("{name} ({})", same + 1);
            }
            found.push(Found {
                id: id.unwrap_or_else(|| name.clone()),
                name,
                activate,
            });
        }
        Ok(found)
    }

    /// What reads the pictures of a camera, one after the other.
    fn reader(&self, source: &IMFMediaSource) -> Result<IMFSourceReader> {
        let wanted = self.attributes()?;
        // SAFETY: on success, the pointer is an object that is ours. It switches the
        // camera off when it is let go.
        unsafe {
            wanted.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            let mut made = std::ptr::null_mut();
            (self.with.make_reader)(source.as_raw(), wanted.as_raw(), &mut made).ok()?;
            Ok(IMFSourceReader::from_raw(made))
        }
    }

    /// Have the pictures written in a way that is understood, whatever the camera
    /// does.
    fn convert(&self, reader: &IMFSourceReader) -> Result<()> {
        // SAFETY: on success, the pointer is an object that is ours.
        unsafe {
            let mut made = std::ptr::null_mut();
            (self.with.make_media_type)(&mut made).ok()?;
            let kind = IMFMediaType::from_raw(made);
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(STREAM, None, &kind)
        }
    }
}

impl Drop for Foundation {
    fn drop(&mut self) {
        // SAFETY: undoes what `start` did; what was made meanwhile is gone.
        unsafe {
            let _ = (self.with.shutdown)();
            if self.has_com {
                CoUninitialize();
            }
        }
    }
}

/// A camera that is there.
struct Found {
    activate: IMFActivate,
    name: String,
    id: String,
}

/// Something in letters about a camera.
fn told(about: &IMFActivate, key: &GUID) -> Option<String> {
    let (mut text, mut length) = (PWSTR::null(), 0);
    // SAFETY: on success, the text is `length` long, and ours to free.
    unsafe {
        about.GetAllocatedString(key, &mut text, &mut length).ok()?;
        let read = text.to_string();
        CoTaskMemFree(Some(text.0.cast()));
        read.ok().filter(|t| !t.trim().is_empty())
    }
}

fn explain(e: &Error) -> MediaError {
    MediaError::Device(match e.code() {
        MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED => "la caméra a été débranchée".into(),
        MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED | MF_E_HW_MFT_FAILED_START_STREAMING => {
            "un autre programme utilise déjà cette caméra".into()
        }
        E_ACCESSDENIED => "Windows refuse l'accès à la caméra : autorisez les applications de \
                           bureau dans Paramètres › Confidentialité › Caméra"
            .into(),
        code => format!("la caméra ne répond pas comme prévu ({:#010x})", code.0),
    })
}

pub fn cameras() -> std::result::Result<Vec<Device>, MediaError> {
    let foundation = Foundation::start()?;
    let found = foundation.cameras().map_err(|e| explain(&e))?;
    let device = |f: Found| Device {
        id: f.id,
        name: f.name,
    };
    Ok(found.into_iter().map(device).collect())
}

/// A picture as the camera gave it.
struct Shot {
    coding: Coding,
    size: (u32, u32),
    stride: usize,
    data: Vec<u8>,
}

#[derive(Default)]
struct State {
    latest: Option<Shot>,
    ended: Option<MediaError>,
    /// Nobody wants the camera any more.
    unwanted: bool,
    /// The camera was let go.
    done: bool,
}

/// What the thread of the camera and its owner share.
#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state());
        self.changed.notify_all();
    }

    /// Wait until `ready`, `patience` at most.
    fn wait(&self, patience: Duration, ready: fn(&State) -> bool) -> MutexGuard<'_, State> {
        let wait = self
            .changed
            .wait_timeout_while(self.state(), patience, |s| !ready(s));
        wait.unwrap_or_else(PoisonError::into_inner).0
    }
}

/// A camera at work.
struct Camera(Arc<Shared>);

pub fn film(id: &str, wish: Wish) -> std::result::Result<Box<dyn Film>, MediaError> {
    let shared = Arc::new(Shared::default());
    let (theirs, id) = (shared.clone(), id.to_string());
    let work = move || {
        let ended = work(&theirs, &id, wish).err();
        theirs.update(|s| (s.ended, s.done) = (ended, true));
    };
    let thread = std::thread::Builder::new().name("camera".into());
    thread.spawn(work)?;
    Ok(Box::new(Camera(shared)))
}

impl Film for Camera {
    fn next(
        &mut self,
        patience: Duration,
        seen: &mut dyn FnMut(&Raw<'_>),
    ) -> std::result::Result<bool, MediaError> {
        let ready = |s: &State| s.latest.is_some() || s.done;
        let (latest, ended) = {
            let mut state = self.0.wait(patience, ready);
            (state.latest.take(), state.ended.take())
        };
        if let Some(e) = ended {
            return Err(e);
        }
        Ok(latest.is_some_and(|s| show(s.coding, s.size, s.stride, &s.data, seen)))
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.0.update(|s| s.unwanted = true);
        // It may be wanted again right away, otherwise set.
        drop(self.0.wait(GOODBYE, |s| s.done));
    }
}

fn work(shared: &Shared, id: &str, wish: Wish) -> std::result::Result<(), MediaError> {
    let foundation = Foundation::start()?;
    let found = foundation.cameras().map_err(|e| explain(&e))?;
    let mut found = found.into_iter().filter(|f| id.is_empty() || f.id == id);
    let Some(chosen) = found.next() else {
        return Err(MediaError::Device("caméra introuvable".into()));
    };
    // SAFETY: the kind of object that cameras are.
    let source = unsafe { chosen.activate.ActivateObject::<IMFMediaSource>() };
    let film = source
        .and_then(|source| foundation.reader(&source))
        .and_then(|reader| read(shared, &foundation, &reader, wish));
    // SAFETY: undoes the activation above.
    let _ = unsafe { chosen.activate.ShutdownObject() };
    film.map_err(|e| explain(&e))
}

/// The ways of working of whatever is read, with their number.
fn modes(reader: &IMFSourceReader) -> Vec<(u32, Mode)> {
    let mut modes = Vec::new();
    for i in 0..500 {
        // SAFETY: fails after the last one.
        let Ok(kind) = (unsafe { reader.GetNativeMediaType(STREAM, i) }) else {
            break;
        };
        modes.extend(describe(&kind).map(|mode| (i, mode)));
    }
    modes
}

/// `None` if it is not understood.
fn describe(kind: &IMFMediaType) -> Option<Mode> {
    // Two numbers in one.
    let pair = |key| {
        // SAFETY: only reads.
        let both = unsafe { kind.GetUINT64(key) }.ok()?;
        Some(((both >> 32) as u32, both as u32))
    };
    // SAFETY: only reads.
    let coding = unsafe { kind.GetGUID(&MF_MT_SUBTYPE) }.ok()?;
    let coding = CODINGS.iter().find(|c| c.0 == coding)?.1;
    let rate = pair(&MF_MT_FRAME_RATE).filter(|(_, d)| *d > 0);
    Some(Mode {
        coding,
        size: pair(&MF_MT_FRAME_SIZE)?,
        rate: rate.map(|(n, d)| f64::from(n) / f64::from(d)),
    })
}

/// How many bytes apart the rows are, in pictures of `length` bytes that are not
/// compressed: as told, if there are enough.
fn stride(kind: &IMFMediaType, mode: Mode, length: usize) -> usize {
    let (width, height) = (
        mode.size.0.next_multiple_of(2) as usize,
        mode.size.1 as usize,
    );
    let (least, whole) = match mode.coding {
        Coding::Plain(Layout::Yuyv) => (width * 2, height),
        _ => (width, height + height.div_ceil(2)),
    };
    // SAFETY: only reads.
    let told = unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.unwrap_or(0) as usize;
    if told > least && told.saturating_mul(whole) <= length {
        told
    } else {
        least
    }
}

/// Read pictures until nobody wants them any more, or there are none.
fn read(
    shared: &Shared,
    foundation: &Foundation,
    reader: &IMFSourceReader,
    wish: Wish,
) -> Result<()> {
    let mut modes = modes(reader);
    modes.sort_by(|a, b| a.1.distance(wish).total_cmp(&b.1.distance(wish)));
    // SAFETY: calls on an object that lives, with places for what they give.
    unsafe {
        reader.SetStreamSelection(ALL_STREAMS, false)?;
        reader.SetStreamSelection(STREAM, true)?;
        let accepted = modes.iter().take(4).any(|(i, mode)| {
            let kind = reader.GetNativeMediaType(STREAM, *i);
            let set = kind.and_then(|k| reader.SetCurrentMediaType(STREAM, None, &k));
            tracing::debug!("caméra : {mode:?}, {set:?}");
            set.is_ok()
        });
        if !accepted {
            foundation.convert(reader)?;
        }
        let mut kind = reader.GetCurrentMediaType(STREAM)?;
        while !shared.state().unwanted {
            let (mut flags, mut sample) = (0, None::<IMFSample>);
            let (to_flags, to_sample) = (Some(&raw mut flags), Some(&raw mut sample));
            reader.ReadSample(STREAM, 0, None, to_flags, None, to_sample)?;
            let over = MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0;
            if flags & over as u32 != 0 {
                return Err(MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED.into());
            }
            if flags != 0 {
                kind = reader.GetCurrentMediaType(STREAM)?;
            }
            let (Some(sample), Some(mode)) = (sample, describe(&kind)) else {
                continue;
            };
            let data = copy(&sample)?;
            let shot = Shot {
                coding: mode.coding,
                size: mode.size,
                stride: stride(&kind, mode, data.len()),
                data,
            };
            shared.update(|s| s.latest = Some(shot));
        }
    }
    Ok(())
}

/// The bytes of a picture, without anything between its rows.
fn copy(sample: &IMFSample) -> Result<Vec<u8>> {
    // SAFETY: once locked, the bytes are there until unlocked, and copied in between.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut at, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut at, None, Some(&mut length))?;
        let data = if at.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(at, length as usize).to_vec()
        };
        buffer.Unlock()?;
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// There is no camera where the tests run, but the same objects read films. Give
    /// the path of one with `OVA_FILM`.
    #[test]
    #[ignore = "needs a film"]
    fn a_film_is_read_like_a_camera() {
        type FromUrl = unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT;
        let path = std::env::var("OVA_FILM").unwrap();
        let path = windows::core::HSTRING::from(path);
        let foundation = Foundation::start().unwrap();
        // SAFETY: as documented; the object made is ours.
        let reader = unsafe {
            let library = LoadLibraryW(w!("mfreadwrite.dll")).unwrap();
            let make = GetProcAddress(library, s!("MFCreateSourceReaderFromURL")).unwrap();
            let make = transmute::<Unknown, FromUrl>(make);
            let mut made = std::ptr::null_mut();
            let wanted = foundation.attributes().unwrap();
            make(PCWSTR(path.as_ptr()), wanted.as_raw(), &mut made)
                .ok()
                .unwrap();
            IMFSourceReader::from_raw(made)
        };
        let wish = Wish {
            size: (640, 360),
            rate: 15,
        };
        let all = modes(&reader);
        println!("{all:?}");
        let shared = Shared::default();
        let end = std::thread::scope(|scope| {
            let look = scope.spawn(|| {
                let (mut count, mut mean) = (0, 0.0);
                loop {
                    let mut state =
                        shared.wait(Duration::from_secs(5), |s| s.latest.is_some() || s.done);
                    let Some(shot) = state.latest.take() else {
                        break;
                    };
                    drop(state);
                    let seen = &mut |raw: &Raw<'_>| {
                        count += 1;
                        let sum: u64 = raw.data.iter().map(|v| u64::from(*v)).sum();
                        mean = sum as f64 / raw.data.len() as f64;
                    };
                    assert!(show(shot.coding, shot.size, shot.stride, &shot.data, seen));
                }
                (count, mean)
            });
            let end = read(&shared, &foundation, &reader, wish);
            shared.update(|s| s.done = true);
            println!("images : {:?}", look.join().unwrap());
            end
        });
        println!("fin : {end:?}");
        assert!(!all.is_empty() || end.is_ok());
    }

    #[test]
    fn a_camera_that_is_not_there() {
        // Nothing is switched on by asking.
        println!("caméras : {:?}", cameras());
        let wish = Wish {
            size: (640, 360),
            rate: 15,
        };
        let mut film = film("une caméra qui n'existe pas", wish).unwrap();
        let end = film.next(Duration::from_secs(20), &mut |_| {});
        println!("{}", end.unwrap_err());
    }
}
