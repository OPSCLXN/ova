//! A camera of the system, for real. Needs one made for tests (the kernel's `vivid`
//! driver), never the computer's own, hence ignored by default: see
//! docs/milestones/M12-media.md.
#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use ova_media::sight::{Sight, SystemSight, Wish};
use ova_media::video::{Matrix, Yuv};

#[test]
#[ignore = "needs the kernel's test camera"]
fn the_test_camera_films() {
    let cameras = SystemSight.cameras().unwrap();
    println!("caméras : {cameras:#?}");
    let camera = cameras
        .iter()
        .find(|c| c.id.contains("vivid"))
        .expect("the test camera, and no other");

    for (size, rate) in [
        ((320, 180), 12),
        ((640, 360), 15),
        ((1280, 720), 20),
        ((1920, 1080), 10),
    ] {
        let wish = Wish { size, rate };
        let mut film = SystemSight.film_camera(&camera.id, wish).unwrap();
        // The one that is in use cannot be used twice.
        let second = SystemSight.film_camera(&camera.id, wish).map(|_| ());
        println!("à deux : {}", second.unwrap_err());

        let (begun, mut count, mut sizes) = (Instant::now(), 0, Vec::new());
        let mut colours = std::collections::BTreeSet::new();
        while begun.elapsed() < Duration::from_secs(2) {
            let seen = film
                .next(Duration::from_millis(300), &mut |raw| {
                    assert!(raw.is_sound(), "{raw:?}");
                    sizes.push((raw.layout, raw.width, raw.height));
                    let small = Yuv::from_raw(raw, (160, 90)).unwrap();
                    let rgb = small.view().to_rgb(160, 90, Matrix::Bt601);
                    for pixel in rgb.as_chunks::<3>().0 {
                        colours.insert(pixel.map(|v| v / 86));
                    }
                })
                .unwrap();
            count += u32::from(seen);
        }
        sizes.dedup();
        println!(
            "{wish:?} : {count} images en 2 s, {sizes:?}, {} couleurs",
            colours.len()
        );
        assert_eq!(sizes.len(), 1, "always the same");
        // Virtual machines are slow, but not that slow.
        assert!(count >= rate, "{count} pictures in two seconds");
        // Its picture is made of colour bars.
        assert!(colours.len() >= 6, "{colours:?}");
    }

    let nobody = SystemSight.film_camera(
        "une autre",
        Wish {
            size: (640, 360),
            rate: 15,
        },
    );
    assert!(nobody.is_err());
}

/// Runs last, in alphabetical order: there is no camera any more after it.
#[test]
#[ignore = "needs the kernel's test camera, and pulls it out"]
fn unplugged_it_says_so() {
    let camera = &SystemSight.cameras().unwrap()[0];
    assert!(camera.id.contains("vivid"), "{camera:?}");
    let wish = Wish {
        size: (640, 360),
        rate: 15,
    };
    let mut film = SystemSight.film_camera(&camera.id, wish).unwrap();
    let mut next = || film.next(Duration::from_millis(300), &mut |_| {});
    while !next().unwrap() {}
    std::fs::write("/sys/bus/platform/drivers/vivid/unbind", "vivid.0").unwrap();
    let begun = Instant::now();
    let error = loop {
        assert!(
            begun.elapsed() < Duration::from_secs(3),
            "it went unnoticed"
        );
        if let Err(e) = next() {
            break e;
        }
    };
    println!("{error} ({} ms)", begun.elapsed().as_millis());
    assert!(error.to_string().contains("débranchée"), "{error}");
    drop(film);
    assert_eq!(SystemSight.cameras().unwrap(), []);
}
