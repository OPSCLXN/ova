//! PulseAudio and `PipeWire`, through the protocol they share.

use std::ffi::CString;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{
    ChannelMap, PlaybackStreamParams, Prop, Props, RecordStreamParams, SampleFormat, SampleSpec,
};
use pulseaudio::{AsPlaybackSource, Client, ClientError};

use super::{read_samples, write_samples, Alarm, Device, Devices, Heard, SoundStream, Wanted};
use crate::voice::SAMPLE_RATE;
use crate::MediaError;

/// Sound kept ahead by the server, in milliseconds: enough for a busy computer,
/// little enough for a conversation.
const AHEAD: u32 = 40;

/// Milliseconds asked for, or given, at a time.
const PIECE: u32 = 10;

/// Bytes in the password the sound server shares with the user's programs.
const COOKIE: usize = 256;

fn bytes(milliseconds: u32, channels: u8) -> u32 {
    SAMPLE_RATE / 1000 * milliseconds * 4 * u32::from(channels)
}

fn explain(e: &ClientError) -> MediaError {
    use pulseaudio::protocol::PulseError;
    MediaError::Device(match e {
        ClientError::ServerError(PulseError::NoEntity) => "aucun appareil de son".into(),
        ClientError::ServerError(PulseError::AccessDenied) => "accès refusé".into(),
        ClientError::Disconnected => "le serveur de son s'est arrêté".into(),
        ClientError::Protocol(e) => format!("réponse incomprise du serveur de son ({e})"),
        other => other.to_string(),
    })
}

/// Where the sound server may be listening.
fn sockets() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(servers) = var("PULSE_SERVER") {
        // Several may be given; a prefix in braces limits one to a machine.
        for server in servers.to_string_lossy().split_whitespace() {
            let server = server.rsplit_once('}').map_or(server, |(_, s)| s);
            let path = server.strip_prefix("unix:").unwrap_or(server);
            if path.starts_with('/') {
                found.push(path.into());
            }
        }
        return found;
    }
    if let Some(folder) = var("PULSE_RUNTIME_PATH") {
        found.push(PathBuf::from(folder).join("native"));
    }
    if let Some(folder) = var("XDG_RUNTIME_DIR") {
        found.push(PathBuf::from(folder).join("pulse/native"));
    }
    found
}

/// Reach the sound server. `None` if there is none.
pub fn connect() -> Option<Result<Client, MediaError>> {
    let socket = sockets().iter().find_map(|p| UnixStream::connect(p).ok())?;
    // A server that never answers must not block the program for ever.
    let _ = socket.set_read_timeout(Some(Duration::from_secs(4)));
    // Without the right one the user is recognised by the socket itself, but
    // PulseAudio hangs up on a cookie of the wrong size.
    let cookie = pulseaudio::cookie_path_from_env()
        .and_then(|p| std::fs::read(p).ok())
        .filter(|c| c.len() == COOKIE)
        .unwrap_or_else(|| vec![0; COOKIE]);
    let cookie = Some(cookie);
    let client = without_signals(|| Client::new_unix(c"Ova", socket, cookie));
    Some(client.map_err(|e| explain(&e)))
}

/// Run something whose threads must never be interrupted by a signal: the one
/// that talks to the sound server would take it for a failure, and resizing the
/// terminal sends one.
#[allow(unsafe_code)]
fn without_signals<T>(run: impl FnOnce() -> T) -> T {
    // SAFETY: both sets are plain memory filled by the C library before being
    // read, and only the mask of the current thread is changed, then put back.
    // New threads inherit it.
    unsafe {
        let mut all = std::mem::zeroed::<libc::sigset_t>();
        let mut before = std::mem::zeroed::<libc::sigset_t>();
        libc::sigfillset(&raw mut all);
        libc::pthread_sigmask(libc::SIG_SETMASK, &raw const all, &raw mut before);
        let result = run();
        libc::pthread_sigmask(libc::SIG_SETMASK, &raw const before, std::ptr::null_mut());
        result
    }
}

/// The microphones and speakers there are.
pub fn devices(server: &Client) -> Result<Devices, MediaError> {
    let label = |name: &CString, description: Option<&CString>| Device {
        id: name.to_string_lossy().into_owned(),
        name: description.unwrap_or(name).to_string_lossy().into_owned(),
    };
    let sources = block_on(server.list_sources()).map_err(|e| explain(&e))?;
    let sinks = block_on(server.list_sinks()).map_err(|e| explain(&e))?;
    Ok(Devices {
        inputs: sources
            .iter()
            // What the speakers play is no microphone.
            .filter(|s| s.monitor_of_sink_index.is_none())
            .map(|s| label(&s.name, s.description.as_ref()))
            .collect(),
        outputs: sinks
            .iter()
            .map(|s| label(&s.name, s.description.as_ref()))
            .collect(),
    })
}

fn format(channels: u8) -> (SampleSpec, ChannelMap) {
    let spec = SampleSpec {
        format: SampleFormat::Float32Le,
        channels,
        sample_rate: SAMPLE_RATE,
    };
    let map = if channels == 1 {
        ChannelMap::mono()
    } else {
        ChannelMap::stereo()
    };
    (spec, map)
}

/// What the desktop is told of a stream.
fn purpose() -> Props {
    let mut props = Props::new();
    props.set(Prop::MediaName, c"Ova");
    props.set(Prop::MediaRole, c"phone");
    props
}

/// The device wanted among those there are; `None` for the system's choice.
///
/// Asking for one that is gone must not end up on another one unnoticed, which is
/// what `PipeWire` does.
fn device<'a>(
    wanted: &str,
    mut names: impl Iterator<Item = &'a CString>,
) -> Result<Option<CString>, MediaError> {
    if wanted.is_empty() {
        return Ok(None);
    }
    let found = names.find(|name| name.as_bytes() == wanted.as_bytes());
    let gone = || MediaError::Device("appareil introuvable".into());
    found.map(|name| Some(name.clone())).ok_or_else(gone)
}

/// Listen to a microphone.
pub fn listen(server: &Client, input: &str, mut heard: Heard) -> Result<SoundStream, MediaError> {
    let (sample_spec, channel_map) = format(1);
    let all = block_on(server.list_sources()).map_err(|e| explain(&e))?;
    let params = RecordStreamParams {
        sample_spec,
        channel_map,
        source_name: device(input, all.iter().map(|s| &s.name))?,
        buffer_attr: BufferAttr {
            fragment_size: bytes(PIECE, 1),
            ..BufferAttr::default()
        },
        flags: StreamFlags {
            adjust_latency: true,
            ..StreamFlags::default()
        },
        props: purpose(),
        ..RecordStreamParams::default()
    };
    let lost = Arc::new(AtomicBool::new(false));
    let alarm = Alarm(lost.clone());
    let mut samples = Vec::new();
    let stream = server.create_record_stream(params, move |bytes: &[u8]| {
        let _ = &alarm;
        samples.clear();
        read_samples(bytes, &mut samples);
        heard(&samples);
    });
    let stream = block_on(stream).map_err(|e| explain(&e))?;
    Ok(SoundStream::new((stream, server.clone()), lost))
}

/// Play through speakers.
pub fn play(
    server: &Client,
    output: &str,
    channels: u8,
    mut fill: Wanted,
) -> Result<SoundStream, MediaError> {
    let (sample_spec, channel_map) = format(channels);
    let all = block_on(server.list_sinks()).map_err(|e| explain(&e))?;
    let params = PlaybackStreamParams {
        sample_spec,
        channel_map,
        sink_name: device(output, all.iter().map(|s| &s.name))?,
        buffer_attr: BufferAttr {
            max_length: u32::MAX,
            target_length: bytes(AHEAD, channels),
            // Begin at once, and again at once after a hiccup.
            pre_buffering: bytes(PIECE, channels),
            minimum_request_length: bytes(PIECE, channels),
            ..BufferAttr::default()
        },
        flags: StreamFlags {
            adjust_latency: true,
            ..StreamFlags::default()
        },
        props: purpose(),
        ..PlaybackStreamParams::default()
    };
    let lost = Arc::new(AtomicBool::new(false));
    let alarm = Alarm(lost.clone());
    let frame = 4 * usize::from(channels);
    let mut samples = Vec::new();
    let source = move |bytes: &mut [u8]| {
        let _ = &alarm;
        // Giving nothing would end the stream.
        let size = bytes.len() / frame * frame;
        if size == 0 {
            bytes.fill(0);
            return bytes.len();
        }
        samples.resize(size / 4, 0.0);
        fill(&mut samples);
        write_samples(&samples, bytes);
        size
    };
    let stream = server.create_playback_stream(params, source.as_playback_source());
    let stream = block_on(stream).map_err(|e| explain(&e))?;
    Ok(SoundStream::new((stream, server.clone()), lost))
}
