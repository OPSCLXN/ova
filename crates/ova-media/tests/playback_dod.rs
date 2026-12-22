//! The **M4 Definition of Done**: smooth, bounded playback with synchronised
//! audio — exercised on a real decoded GIF through the whole pipeline.
//!
//! A GIF is encoded in-memory (so there is no binary fixture), decoded by the
//! real [`GifSource`], and driven through the [`Player`] with synthetic time so
//! the assertions are deterministic.

use std::time::Duration;

use ova_media::{AudioClock, Frame, FrameSource, GifSource, Player};

/// Encode an `n`-frame GIF, each frame a solid colour `(i, 0, 0)`, each shown
/// for 40 ms (25 fps). Returns the encoded bytes.
fn encode_gif(n: u8) -> Vec<u8> {
    let (w, h) = (4u16, 4u16);
    let mut out = Vec::new();
    {
        let mut enc = gif::Encoder::new(&mut out, w, h, &[]).unwrap();
        enc.set_repeat(gif::Repeat::Infinite).unwrap();
        for i in 0..n {
            let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for _ in 0..(w as usize) * (h as usize) {
                rgba.extend_from_slice(&[i, 0, 0, 255]);
            }
            let mut frame = gif::Frame::from_rgba_speed(w, h, &mut rgba, 10);
            frame.delay = 4; // 40 ms
            enc.write_frame(&frame).unwrap();
        }
    }
    out
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn smooth_bounded_playback_over_a_real_gif() {
    let bytes = encode_gif(10);
    let src = GifSource::from_bytes(&bytes).unwrap();
    assert_eq!(src.info().frame_count, Some(10));
    assert_eq!(src.info().duration, Some(ms(400))); // 10 * 40 ms

    // Tiny buffer vs a longer stream: memory must stay bounded.
    let mut player = Player::new(src, ms(0), 3);
    player.play(ms(0));

    // Step in real-time-sized increments (40 ms per frame) and collect what is
    // shown. Nothing should ever be dropped at this cadence.
    let mut shown = Vec::new();
    for step in 0..10 {
        let now = ms(step * 40);
        if let Some(frame) = player.present(now) {
            shown.push(frame.pixel(0, 0)[0]);
        }
        assert!(player.queued() <= 3, "decode-ahead must stay bounded");
    }
    assert_eq!(shown, (0u8..10).collect::<Vec<_>>());
    assert_eq!(player.stats().presented, 10);
    assert_eq!(player.stats().dropped, 0);
}

#[test]
fn a_stall_drops_late_frames_instead_of_lagging() {
    let bytes = encode_gif(10);
    let mut player = Player::new(GifSource::from_bytes(&bytes).unwrap(), ms(0), 8);
    player.play(ms(0));
    player.present(ms(0)); // frame 0

    // Simulate the renderer stalling: the next present is much later. Playback
    // must jump to the frame due *now*, not crawl through the backlog.
    let frame = player.present(ms(360)).unwrap(); // 360 ms → frame 9
    assert_eq!(frame.pixel(0, 0)[0], 9);
    assert!(player.stats().dropped >= 8, "late frames should be dropped");
}

#[test]
fn audio_is_the_sync_master() {
    let bytes = encode_gif(10);
    let mut player = Player::new(GifSource::from_bytes(&bytes).unwrap(), ms(0), 8);
    // 1 kHz mono: 1 frame of audio == 1 ms of media time.
    let audio = AudioClock::new(1000, 1);
    player.use_audio_master(audio.clone());
    player.play(ms(0));

    // The video follows where the audio actually is, regardless of wall time.
    audio.add_frames(40); // 40 ms → frame 1
    assert_eq!(player.present(ms(99_999)).unwrap().pixel(0, 0)[0], 1);
    audio.add_frames(280); // 320 ms → frame 8
    assert_eq!(player.present(ms(0)).unwrap().pixel(0, 0)[0], 8);
}

#[test]
fn composited_frame_is_terminal_ready_rgb() {
    // The client blits RGB; a decoded RGBA frame composites cleanly over a bg.
    let bytes = encode_gif(1);
    let mut src = GifSource::from_bytes(&bytes).unwrap();
    let frame: Frame = src.next_frame().unwrap().unwrap();
    let rgb = frame.composite_over([0, 0, 0]);
    assert_eq!(rgb.len(), (frame.width() * frame.height() * 3) as usize);
    // Fully opaque frame 0 is colour (0,0,0) here; a scaled copy keeps size.
    let small = frame.scaled(2, 2);
    assert_eq!((small.width(), small.height()), (2, 2));
}
