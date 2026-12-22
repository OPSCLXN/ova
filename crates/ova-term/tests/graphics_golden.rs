//! End-to-end golden tests for the graphics encoders, through the public API.
//!
//! A fixed 2×2 four-color swatch is encoded into a 2×2 cell box with 1×1-pixel
//! cells, so no resampling happens and the byte stream is fully determined. The
//! kitty and sixel sequences are pinned exactly; the iTerm2 sequence is checked
//! for its framing and self-consistent size (the embedded PNG is golden-tested
//! in the crate's unit tests).

use ova_term::{
    encoder_for, CellMetrics, GraphicsEncoder, ImageTier, Iterm2Encoder, KittyEncoder, Rgb,
    RgbImage, SixelEncoder,
};

/// A 2×2 image: red, green / blue, white (row-major).
fn swatch() -> RgbImage {
    RgbImage::from_fn(2, 2, |x, y| match (x, y) {
        (0, 0) => Rgb::new(255, 0, 0),
        (1, 0) => Rgb::new(0, 255, 0),
        (0, 1) => Rgb::new(0, 0, 255),
        _ => Rgb::new(255, 255, 255),
    })
}

const ONE_PX: CellMetrics = CellMetrics { w: 1, h: 1 };

#[test]
fn kitty_sequence_is_golden() {
    let out = KittyEncoder.encode(&swatch(), 2, 2, ONE_PX);
    // f=24 RGB, 2×2 px (s,v), displayed in 2×2 cells (c,r), one chunk (m=0).
    // Payload = base64 of FF0000 00FF00 0000FF FFFFFF = "/wAAAP8AAAD/////".
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "\x1b_Ga=T,f=24,s=2,v=2,c=2,r=2,m=0;/wAAAP8AAAD/////\x1b\\"
    );
}

#[test]
fn sixel_sequence_is_golden() {
    let out = SixelEncoder::default().encode(&swatch(), 2, 2, ONE_PX);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "\x1bPq\"1;1;2;2\
         #0;2;100;0;0#1;2;0;0;100#2;2;0;100;0#3;2;100;100;100\
         #0@$#1A$#2?@$#3?A\
         \x1b\\"
    );
}

#[test]
fn iterm2_sequence_framing_is_golden() {
    let s = String::from_utf8(Iterm2Encoder.encode(&swatch(), 2, 2, ONE_PX)).unwrap();
    let prefix = "\x1b]1337;File=inline=1;size=";
    assert!(s.starts_with(prefix));
    assert!(s.contains(";width=2;height=2;preserveAspectRatio=1:"));
    assert!(s.ends_with('\u{07}'));

    // The declared size equals the base64-decoded payload length (the PNG).
    let size: usize = s[prefix.len()..]
        .split(';')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let payload = s.rsplit(':').next().unwrap().trim_end_matches('\u{07}');
    let decoded_len = payload.len() / 4 * 3 - payload.matches('=').count();
    assert_eq!(decoded_len, size);
}

#[test]
fn encoder_for_selects_and_matches_concrete() {
    let via_trait = encoder_for(ImageTier::Kitty).unwrap();
    assert_eq!(via_trait.name(), "kitty");
    assert_eq!(
        via_trait.encode(&swatch(), 2, 2, ONE_PX),
        KittyEncoder.encode(&swatch(), 2, 2, ONE_PX)
    );
    assert!(encoder_for(ImageTier::HalfBlock).is_none());
}

#[test]
fn encoders_are_deterministic() {
    assert_eq!(
        KittyEncoder.encode(&swatch(), 3, 3, ONE_PX),
        KittyEncoder.encode(&swatch(), 3, 3, ONE_PX)
    );
    assert_eq!(
        SixelEncoder::default().encode(&swatch(), 3, 3, ONE_PX),
        SixelEncoder::default().encode(&swatch(), 3, 3, ONE_PX)
    );
    assert_eq!(
        Iterm2Encoder.encode(&swatch(), 3, 3, ONE_PX),
        Iterm2Encoder.encode(&swatch(), 3, 3, ONE_PX)
    );
}
