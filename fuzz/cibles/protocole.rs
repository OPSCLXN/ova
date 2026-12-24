//! Frames and messages: whatever comes is refused or understood, and what is understood
//! is written back the same.
#![no_main]

use std::fmt::Debug;

use libfuzzer_sys::fuzz_target;
use ova_proto::frame::FrameDecoder;
use ova_proto::{decode_control, decode_payload, encode_payload, ClientFrame, ServerFrame};
use serde::de::DeserializeOwned;
use serde::Serialize;

fn same<T: Serialize + DeserializeOwned + PartialEq + Debug>(data: &[u8]) {
    let Ok(message) = decode_payload::<T>(data) else {
        return;
    };
    if let Ok(bytes) = encode_payload(&message) {
        assert_eq!(decode_payload::<T>(&bytes).unwrap(), message);
    }
}

fuzz_target!(|data: &[u8]| {
    same::<ClientFrame>(data);
    same::<ServerFrame>(data);
    let Some((step, data)) = data.split_first() else {
        return;
    };
    let mut decoder = FrameDecoder::new();
    for piece in data.chunks(usize::from(*step).max(1)) {
        decoder.push(piece);
        loop {
            match decoder.next_frame() {
                Ok(Some((_, payload))) => {
                    let _ = decode_control::<ClientFrame>(&payload);
                    let _ = decode_control::<ServerFrame>(&payload);
                }
                Ok(None) => break,
                Err(_) => return,
            }
        }
    }
});
