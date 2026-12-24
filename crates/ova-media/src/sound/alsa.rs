//! ALSA without a sound server, through the tools that come with it (`arecord`
//! and `aplay`): only the system's own choice of devices can be used.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::{read_samples, write_samples, Alarm, Device, Devices, Heard, SoundStream, Wanted};
use crate::voice::SAMPLE_RATE;
use crate::MediaError;

/// Samples read or written at a time: 10 ms.
const PIECE: usize = SAMPLE_RATE as usize / 100;

/// A running tool, stopped when this is dropped.
struct Tool(Child);

impl Drop for Tool {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(program: &str, channels: u8) -> Result<Child, MediaError> {
    let mut command = Command::new(program);
    command
        .args(["-q", "-t", "raw", "-f", "FLOAT_LE", "--buffer-time=60000"])
        .args(["-r", &SAMPLE_RATE.to_string(), "-c", &channels.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command.spawn().map_err(|e| {
        MediaError::Device(if e.kind() == ErrorKind::NotFound {
            "aucun serveur de son (PulseAudio ou PipeWire), et alsa-utils n'est pas installé".into()
        } else {
            e.to_string()
        })
    })
}

/// Whether ALSA knows a device of this sort: `playback` or `capture`.
fn any(sort: &str) -> bool {
    std::fs::read_to_string("/proc/asound/pcm").is_ok_and(|list| list.contains(sort))
}

/// The system's choice, if there is any device at all.
pub fn devices() -> Result<Devices, MediaError> {
    let choice = || {
        vec![Device {
            id: "default".into(),
            name: "ALSA".into(),
        }]
    };
    let found = Devices {
        inputs: any("capture").then(choice).unwrap_or_default(),
        outputs: any("playback").then(choice).unwrap_or_default(),
    };
    if found == Devices::default() {
        return Err(MediaError::Device("aucun appareil de son".into()));
    }
    Ok(found)
}

/// Listen to the microphone.
pub fn listen(mut heard: Heard) -> Result<SoundStream, MediaError> {
    if !any("capture") {
        return Err(MediaError::Device("aucun micro".into()));
    }
    let mut child = start("arecord", 1)?;
    let output = child.stdout.take();
    let lost = Arc::new(AtomicBool::new(false));
    let alarm = Alarm(lost.clone());
    let tool = Tool(child);
    std::thread::Builder::new()
        .name("micro".into())
        .spawn(move || {
            let _alarm = alarm;
            let Some(mut output) = output else { return };
            let mut bytes = [0; PIECE * 4];
            let mut samples = Vec::new();
            while output.read_exact(&mut bytes).is_ok() {
                samples.clear();
                read_samples(&bytes, &mut samples);
                heard(&samples);
            }
        })?;
    Ok(SoundStream::new(tool, lost))
}

/// Play through the speakers.
pub fn play(channels: u8, mut fill: Wanted) -> Result<SoundStream, MediaError> {
    if !any("playback") {
        return Err(MediaError::Device("aucun haut-parleur".into()));
    }
    let mut child = start("aplay", channels)?;
    let input = child.stdin.take();
    if let Some(input) = &input {
        shorten(input);
    }
    let lost = Arc::new(AtomicBool::new(false));
    let alarm = Alarm(lost.clone());
    let tool = Tool(child);
    std::thread::Builder::new()
        .name("haut-parleur".into())
        .spawn(move || {
            let _alarm = alarm;
            let Some(mut input) = input else { return };
            let mut samples = vec![0.0; PIECE * usize::from(channels)];
            let mut bytes = vec![0; samples.len() * 4];
            loop {
                fill(&mut samples);
                write_samples(&samples, &mut bytes);
                if input.write_all(&bytes).is_err() {
                    return;
                }
            }
        })?;
    Ok(SoundStream::new(tool, lost))
}

/// Make a pipe hold as little as it can: what waits in it is lateness.
#[allow(unsafe_code)]
fn shorten(pipe: &impl AsRawFd) {
    // SAFETY: the descriptor is open for as long as `pipe` is borrowed, and the
    // call only takes integers. If it fails, sound is later than it could be.
    unsafe {
        libc::fcntl(pipe.as_raw_fd(), libc::F_SETPIPE_SZ, 4096);
    }
}
