//! A screen of the system, for real. Needs one made for tests, never the
//! computer's own, hence ignored by default: see docs/milestones/M12-media.md.
#![cfg(any(target_os = "linux", windows))]

use std::time::{Duration, Instant};

use ova_media::sight::{Film, Sight, SystemSight, Wish};
use ova_media::video::{Matrix, Yuv};

/// The colours seen, from the most to the least present.
fn colours(film: &mut dyn Film) -> Vec<([u8; 3], usize)> {
    let begun = Instant::now();
    loop {
        assert!(begun.elapsed() < Duration::from_secs(20), "no picture");
        let mut found = std::collections::BTreeMap::new();
        let seen = film.next(Duration::from_millis(500), &mut |raw| {
            let small = Yuv::from_raw(raw, (160, 90)).unwrap();
            let rgb = small.view().to_rgb(160, 90, Matrix::Bt601);
            for pixel in rgb.as_chunks::<3>().0 {
                *found.entry(pixel.map(|v| v / 32 * 32)).or_insert(0) += 1;
            }
        });
        if seen.unwrap() {
            let mut found: Vec<_> = found.into_iter().collect();
            found.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
            return found;
        }
    }
}

/// Write one down for a person to look at, if there is a folder for that.
fn keep(film: &mut dyn Film, name: &str) {
    let Some(folder) = std::env::var_os("OVA_IMAGES") else {
        return;
    };
    let name = name.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let path = std::path::Path::new(&folder).join(name + ".ppm");
    let mut save = |raw: &ova_media::video::Raw<'_>| {
        let (w, h) = (raw.width / 2 * 2, raw.height / 2 * 2);
        let rgb = Yuv::from_raw(raw, (w, h)).unwrap();
        let rgb = rgb.view().to_rgb(w, h, Matrix::Bt601);
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        out.extend(rgb);
        std::fs::write(&path, out).unwrap();
    };
    for _ in 0..20 {
        if film.next(Duration::from_millis(500), &mut save).unwrap() {
            return;
        }
    }
}

/// How long pictures take, and how many there are when everything moves.
fn pace(film: &mut dyn Film) -> (usize, Duration) {
    let seconds = std::env::var("OVA_SECONDES").map_or(2, |s| s.parse().unwrap());
    let (begun, mut times) = (Instant::now(), Vec::new());
    while begun.elapsed() < Duration::from_secs(seconds) {
        let mut at = None;
        let before = Instant::now();
        if let Err(e) = film.next(Duration::ZERO, &mut |_| at = Some(before.elapsed())) {
            println!("après {} ms : {e}", begun.elapsed().as_millis());
            break;
        }
        times.extend(at);
        std::thread::sleep(Duration::from_millis(1));
    }
    times.sort();
    (
        times.len(),
        times.get(times.len() / 2).copied().unwrap_or_default(),
    )
}

#[test]
#[ignore = "needs a screen made for tests"]
fn the_test_screen_is_seen() {
    let screens = SystemSight.screens().unwrap();
    println!("écrans : {screens:#?}");
    let wish = Wish {
        size: (1280, 720),
        rate: 10,
    };
    for screen in &screens {
        let mut film = match SystemSight.film_screen(&screen.id, wish) {
            Ok(film) => film,
            Err(e) => panic!("{} : {e}", screen.name),
        };
        let colours = colours(&mut *film);
        keep(&mut *film, &screen.id);
        let (count, time) = pace(&mut *film);
        println!(
            "{} : {:?}… · {count} images, {time:?} chacune",
            screen.name,
            &colours[..colours.len().min(4)]
        );
    }
    if let Ok(wanted) = std::env::var("OVA_COULEUR") {
        // The background of the first screen: `r,g,b`.
        let wanted: Vec<u8> = wanted.split(',').map(|v| v.parse().unwrap()).collect();
        let mut film = SystemSight.film_screen(&screens[0].id, wish).unwrap();
        let seen = colours(&mut *film);
        let near = |a: &[u8], b: &[u8]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 40);
        assert!(near(&seen[0].0, &wanted), "{seen:?} rather than {wanted:?}");
    }
}
