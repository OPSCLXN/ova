//! Windows.
//!
//! WASAPI gives and takes sound as the device does it: any rate, any number of
//! channels. What comes in or goes out is converted here.

use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{DeviceId, ErrorKind, FromSample, Sample, SampleFormat, SizedSample, StreamConfig};

use super::{Device, Devices, Heard, SoundStream, Wanted};
use crate::resample::Resampler;
use crate::voice::SAMPLE_RATE;
use crate::MediaError;

fn explain(e: &cpal::Error) -> MediaError {
    MediaError::Device(match e.kind() {
        ErrorKind::DeviceNotAvailable => "appareil introuvable ou débranché".into(),
        ErrorKind::PermissionDenied => {
            "accès refusé : voyez Paramètres > Confidentialité > Microphone".into()
        }
        ErrorKind::DeviceBusy => "appareil occupé par un autre programme".into(),
        ErrorKind::HostUnavailable => "le service audio de Windows est arrêté".into(),
        _ => e.to_string(),
    })
}

fn label(device: &cpal::Device) -> Option<Device> {
    let id = device.id().ok()?.to_string();
    let name = device.description().ok()?.name().to_owned();
    Some(Device { id, name })
}

/// The microphones and speakers there are.
pub fn devices() -> Result<Devices, MediaError> {
    let host = cpal::default_host();
    let inputs = host.input_devices().map_err(|e| explain(&e))?;
    let outputs = host.output_devices().map_err(|e| explain(&e))?;
    Ok(Devices {
        inputs: inputs.filter_map(|d| label(&d)).collect(),
        outputs: outputs.filter_map(|d| label(&d)).collect(),
    })
}

fn find(
    id: &str,
    default: impl FnOnce(&cpal::Host) -> Option<cpal::Device>,
) -> Result<cpal::Device, MediaError> {
    let host = cpal::default_host();
    let device = if id.is_empty() {
        default(&host)
    } else {
        DeviceId::from_str(id)
            .ok()
            .and_then(|id| host.device_by_id(&id))
    };
    device.ok_or_else(|| MediaError::Device("appareil introuvable".into()))
}

/// What to do when a stream has a problem: only those it does not survive count.
fn alarm(lost: &Arc<AtomicBool>) -> impl FnMut(cpal::Error) + Send + 'static {
    let lost = lost.clone();
    move |e| {
        let fatal = matches!(
            e.kind(),
            ErrorKind::DeviceNotAvailable
                | ErrorKind::StreamInvalidated
                | ErrorKind::HostUnavailable
        );
        if fatal {
            lost.store(true, Ordering::Relaxed);
        }
    }
}

/// Listen to a microphone.
pub fn listen(input: &str, heard: Heard) -> Result<SoundStream, MediaError> {
    let device = find(input, HostTrait::default_input_device)?;
    let found = device.default_input_config().map_err(|e| explain(&e))?;
    let config = found.config();
    match found.sample_format() {
        SampleFormat::F32 => listen_as::<f32>(&device, &config, heard),
        SampleFormat::I16 => listen_as::<i16>(&device, &config, heard),
        SampleFormat::I32 => listen_as::<i32>(&device, &config, heard),
        SampleFormat::U8 => listen_as::<u8>(&device, &config, heard),
        other => Err(MediaError::Device(format!("format inconnu ({other})"))),
    }
}

fn listen_as<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut heard: Heard,
) -> Result<SoundStream, MediaError>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels).max(1);
    let mut resampler = Resampler::new(config.sample_rate, SAMPLE_RATE, 1);
    let (mut mono, mut out) = (Vec::new(), Vec::new());
    let lost = Arc::new(AtomicBool::new(false));
    let take = move |samples: &[T], _: &cpal::InputCallbackInfo| {
        mono.clear();
        // A microphone with two channels often fills only one: the loudest wins.
        let loudest = |frame: &[T]| {
            let all = frame.iter().map(|s| f32::from_sample(*s));
            all.fold(0.0f32, |m, s| if s.abs() > m.abs() { s } else { m })
        };
        if channels == 1 {
            mono.extend(samples.iter().map(|s| f32::from_sample(*s)));
        } else {
            mono.extend(samples.chunks_exact(channels).map(loudest));
        }
        out.clear();
        resampler.push(&mono, &mut out);
        if !out.is_empty() {
            heard(&out);
        }
    };
    let stream = device
        .build_input_stream(config.clone(), take, alarm(&lost), None)
        .map_err(|e| explain(&e))?;
    stream.play().map_err(|e| explain(&e))?;
    Ok(SoundStream::new(stream, lost))
}

/// Play through speakers.
pub fn play(output: &str, channels: u8, fill: Wanted) -> Result<SoundStream, MediaError> {
    let device = find(output, HostTrait::default_output_device)?;
    let found = device.default_output_config().map_err(|e| explain(&e))?;
    let config = found.config();
    match found.sample_format() {
        SampleFormat::F32 => play_as::<f32>(&device, &config, channels, fill),
        SampleFormat::I16 => play_as::<i16>(&device, &config, channels, fill),
        SampleFormat::I32 => play_as::<i32>(&device, &config, channels, fill),
        SampleFormat::U8 => play_as::<u8>(&device, &config, channels, fill),
        other => Err(MediaError::Device(format!("format inconnu ({other})"))),
    }
}

fn play_as<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    channels: u8,
    mut fill: Wanted,
) -> Result<SoundStream, MediaError>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    let ours = usize::from(channels);
    let theirs = usize::from(config.channels).max(1);
    let mut resampler = Resampler::new(SAMPLE_RATE, config.sample_rate, ours);
    // Asked for by 5 ms, and converted: what is left waits for the next request.
    let mut piece = vec![0.0; SAMPLE_RATE as usize / 200 * ours];
    let (mut ready, mut used) = (Vec::new(), 0);
    let lost = Arc::new(AtomicBool::new(false));
    let give = move |samples: &mut [T], _: &cpal::OutputCallbackInfo| {
        for frame in samples.chunks_mut(theirs) {
            if used + ours > ready.len() {
                ready.clear();
                used = 0;
                while ready.is_empty() {
                    fill(&mut piece);
                    resampler.push(&piece, &mut ready);
                }
            }
            let ours_now = &ready[used..used + ours];
            used += ours;
            for (i, to) in frame.iter_mut().enumerate() {
                // The first two channels are the front ones; one voice goes to
                // both, and the others stay silent.
                let s = match (theirs, ours) {
                    (1, 2) => (ours_now[0] + ours_now[1]) / 2.0,
                    _ if i < 2 => ours_now[i.min(ours - 1)],
                    _ => 0.0,
                };
                *to = T::from_sample(s);
            }
        }
    };
    let stream = device
        .build_output_stream(config.clone(), give, alarm(&lost), None)
        .map_err(|e| explain(&e))?;
    stream.play().map_err(|e| explain(&e))?;
    Ok(SoundStream::new(stream, lost))
}
