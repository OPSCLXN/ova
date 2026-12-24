//! Films and sounds that people send each other, read as they would be played.
#![no_main]

use std::path::PathBuf;
use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use ova_core::panics::contain;

fuzz_target!(init: ova_fuzz::forgive_libraries(), |data: &[u8]| {
    static PLACE: OnceLock<PathBuf> = OnceLock::new();
    let name = || std::env::temp_dir().join(format!("ova-fichier-{}", std::process::id()));
    let place = PLACE.get_or_init(name);
    std::fs::write(place, data).unwrap();
    let _ = contain(|| ova_media::play::read_through(place));
});
