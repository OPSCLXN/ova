//! What comes from the others in a call: lost, late, twice, or made to harm.
#![no_main]

use std::time::Duration;

use libfuzzer_sys::fuzz_target;
use ova_media::video::{Assembler, Decoder};
use ova_media::voice::Listener;
use ova_media::{split_sender, MediaPacket, MediaStream};

fuzz_target!(|data: &[u8]| {
    let mut now = Duration::from_secs(1);
    let mut ear = Listener::new().unwrap();
    let mut eye = Assembler::new(now);
    let mut decoder = Decoder::new(1920 * 1080).unwrap();
    let mut heard = [0.0; 1920];
    let mut rest = data;
    // Each datagram after its length; then how long until the next.
    while let [length, more, wait, after @ ..] = rest {
        let length = usize::from(u16::from_le_bytes([*length, *more % 8])).min(after.len());
        let (datagram, after) = after.split_at(length);
        rest = after;
        now += Duration::from_millis(u64::from(*wait));
        if let Some(packet) = split_sender(datagram).and_then(|(_, p)| MediaPacket::decode(p)) {
            match packet.stream {
                MediaStream::Audio => ear.push(packet, now),
                _ => eye.push(packet, now),
            }
        }
        ear.read(&mut heard, now);
        assert!(heard.iter().all(|v| v.is_finite()));
        while let Some(received) = eye.take() {
            if decoder.decode(&received.data).is_err() {
                eye.is_damaged();
            }
        }
        let _ = eye.needs(now, Duration::from_millis(40));
    }
});
