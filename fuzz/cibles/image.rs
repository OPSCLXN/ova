//! Pictures that people send each other, made small as in a conversation.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ova_media::Picture;

fuzz_target!(init: ova_fuzz::forgive_libraries(), |data: &[u8]| {
    let fit = (160, 90);
    let Ok(picture) = Picture::decode(data, fit, [30, 30, 46]) else {
        return;
    };
    assert!(!picture.frames.is_empty());
    for still in &picture.frames {
        let (width, height) = (still.width, still.height);
        assert!((1..=fit.0).contains(&width) && (1..=fit.1).contains(&height));
        assert_eq!(still.rgb.len(), width as usize * height as usize * 3);
    }
});
