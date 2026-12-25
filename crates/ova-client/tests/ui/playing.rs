//! Films and sounds people send each other: watched and heard without leaving Ova.
//!
//! The files are those of `ova-media`: films flash and beep at the beginning of each
//! second.

use std::path::{Path, PathBuf};

use ova_term::Rgb;

use crate::calls::{two_people, until};
use crate::people::{write_png, Person, TestServer};

/// Loudness from which something is heard.
const HEARD: f32 = 0.35;

/// What the films show on most of their picture, between two flashes.
const BLUE: Rgb = Rgb::new(0x20, 0x40, 0x60);

fn file(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ova-media/tests/films");
    // With its drive, on Windows: that is how files are dropped into a terminal.
    std::path::absolute(folder.join(name)).unwrap()
}

/// Send files, all in one message.
async fn send(p: &mut Person, files: &[PathBuf]) {
    for (i, path) in files.iter().enumerate() {
        p.paste(&path.display().to_string());
        p.see("Joindre").await;
        p.press("j");
        p.until("les fichiers sont prêts", |screen| {
            screen.matches("· prêt").count() == i + 1
        })
        .await;
    }
    p.press("enter");
    p.calm().await;
}

/// Open the message just received, up to its files.
async fn look_at_last(p: &mut Person, name: &str) {
    p.see("Alice : ").await;
    p.press("ctrl+n");
    p.see(&format!("{name} · ")).await;
    p.press("up");
    assert!(p.marked().contains(name), "{}", p.marked());
}

/// Whether a picture whose right side has this colour is on the screen.
fn sees(p: &mut Person, color: Rgb) -> bool {
    p.screen();
    let far = |a: u8, b: u8| a.abs_diff(b) > 25;
    let near = |a: Rgb| !(far(a.r, color.r) || far(a.g, color.g) || far(a.b, color.b));
    p.films().iter().any(|(_, right)| near(*right))
}

async fn hears(p: &mut Person, what: &str) {
    until(&mut [p], what, |p| p[0].studio.hears() > HEARD).await;
}

/// The line that says how far it is.
fn progress(p: &mut Person) -> String {
    let screen = p.screen();
    let line = screen.lines().rev().find(|l| l.contains(" ♪ "));
    line.unwrap_or_default().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_film_is_watched_from_the_keyboard() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    send(&mut alice, &[file("eclairs.mp4")]).await;
    look_at_last(&mut bob, "eclairs.mp4").await;
    bob.press("space");
    bob.see("Regarder la vidéo").await;
    bob.press("v");
    until(&mut [&mut bob], "le film", |p| sees(p[0], BLUE)).await;
    hears(&mut bob, "le bip").await;
    bob.see("160 × 90").await;
    bob.see("0:03 · ♪ 100 %").await;
    assert_eq!(bob.studio.at_work(), ["casque"]);

    // It waits as long as one likes.
    bob.press("space");
    bob.see("Espace : lire").await;
    bob.wait(100).await;
    let before = progress(&mut bob);
    assert!(before.contains('‖'), "{before}");
    bob.wait(600).await;
    assert_eq!(progress(&mut bob), before);
    assert!(bob.studio.hears() < HEARD);
    assert!(sees(&mut bob, BLUE), "the picture stays");

    // From one moment to another.
    bob.press("home");
    bob.see("‖ 0:00").await;
    bob.press("5");
    bob.see("‖ 0:01").await;
    bob.press("right");
    bob.press("space");
    bob.see("Espace : recommencer").await;
    bob.see("■ 0:03").await;
    bob.press("space");
    bob.see("▶ 0:00").await;
    hears(&mut bob, "le premier bip").await;

    // Less loud, not at all, then again.
    bob.press("down down down");
    bob.see("♪ 70 %").await;
    bob.press("m");
    bob.see("♪ muet").await;
    bob.press("home");
    bob.wait(400).await;
    bob.wait(200).await;
    assert!(bob.studio.hears() < HEARD);
    bob.press("m home");
    bob.see("♪ 70 %").await;
    hears(&mut bob, "le bip, moins fort").await;

    // Everything stops with the window, and the speakers are let go.
    bob.press("esc");
    bob.not_see("♪ 70 %").await;
    until(&mut [&mut bob], "le casque est rendu", |p| {
        p[0].studio.at_work().is_empty()
    })
    .await;
    // Next time, as loud as last time.
    bob.remembers(|state| state.volume == Some(70)).await;
    bob.press("v");
    bob.see("♪ 70 %").await;
    bob.press("up up up esc");
    bob.remembers(|state| state.volume.is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn several_files_one_after_the_other() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    let photo = alice.dir.join("photo.png");
    write_png(&photo, 200, 100);
    let files = [file("pochette.mp3"), photo, file("notes.ogg")];
    send(&mut alice, &files).await;
    look_at_last(&mut bob, "notes.ogg").await;
    bob.press("v");
    // A song, with its cover, which is red.
    bob.see("1/3 · pochette.mp3").await;
    bob.see("Deux notes").await;
    bob.see("Personne").await;
    let red = Rgb::new(0xe0, 0x20, 0x20);
    until(&mut [&mut bob], "la pochette", |p| sees(p[0], red)).await;
    hears(&mut bob, "la chanson").await;
    // It is over long before the time an arrow jumps.
    bob.press("right");
    bob.see("Espace : recommencer").await;

    bob.press("n");
    bob.see("2/3 · photo.png").await;
    bob.see("200 × 100").await;
    bob.not_see("Espace").await;
    until(&mut [&mut bob], "le silence", |p| {
        p[0].studio.at_work().is_empty()
    })
    .await;
    // Between pictures, arrows are enough.
    bob.press("right");
    bob.see("3/3 · notes.ogg").await;
    bob.see("Deux notes").await;
    hears(&mut bob, "l'autre").await;
    bob.press("n");
    bob.see("3/3").await;
    bob.press("pageup pageup pageup");
    bob.see("1/3").await;
    // The one that is on the screen, and no other.
    bob.press("s");
    bob.see("pochette.mp3 enregistré").await;
    let saved = std::fs::read_dir(bob.files().downloads).unwrap();
    let saved: Vec<_> = saved.map(|f| f.unwrap().file_name()).collect();
    assert_eq!(saved, ["pochette.mp3"]);

    // In a small window, what matters most is still there.
    bob.resize(40, 12);
    bob.see("Échap : fermer").await;
    bob.see("0:01").await;
    assert!(!bob.screen().contains("m : muet"));
    bob.resize(24, 6);
    bob.see("Espace").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_film_during_a_call() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    send(&mut alice, &[file("eclairs.mp4")]).await;
    look_at_last(&mut bob, "eclairs.mp4").await;
    bob.press("v");
    hears(&mut bob, "le bip").await;

    // One does not answer a call over a film.
    alice.press("f8");
    bob.see("vous appelle").await;
    bob.press("f8");
    bob.see("Espace : lire").await;
    alice.see("2 en appel").await;
    until(&mut [&mut bob], "un seul casque ouvert", |p| {
        p[0].studio.at_work() == ["casque", "micro"]
    })
    .await;
    bob.wait(1000).await;
    assert!(bob.studio.hears() < HEARD);

    // It is heard among the voices, by whoever watches it only.
    bob.press("home space");
    hears(&mut bob, "le bip pendant l'appel").await;
    assert_eq!(bob.studio.at_work(), ["casque", "micro"]);
    until(&mut [&mut bob], "la fin", |p| {
        p[0].screen().contains("Espace : recommencer")
    })
    .await;
    alice.wait(50).await;
    assert!(alice.studio.hears() < HEARD);
    bob.wait(500).await;
    alice.studio.speak(true);
    hears(&mut bob, "Alice, après le film").await;
    alice.studio.speak(false);

    // The call ends, not the film.
    bob.press("space");
    bob.see("▶").await;
    bob.press("f8");
    until(&mut [&mut bob], "le film continue", |p| {
        p[0].studio.at_work() == ["casque"]
    })
    .await;
    bob.press("home");
    hears(&mut bob, "le bip après l'appel").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_played_is_explained() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    let fake = alice.dir.join("film.mp4");
    std::fs::write(&fake, b"\0\0\0\x18ftypisom et puis rien").unwrap();
    send(&mut alice, &[fake, file("eclairs.webm")]).await;
    look_at_last(&mut bob, "eclairs.webm").await;
    bob.press("v");
    bob.see("Lecture impossible").await;
    bob.press("n");
    bob.see("2/2 · eclairs.webm").await;
    hears(&mut bob, "le bip").await;
    let has_help = std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok();
    if has_help {
        until(&mut [&mut bob], "le film", |p| sees(p[0], BLUE)).await;
    } else {
        bob.see("Pas d'images (VP9)").await;
        bob.see("ffmpeg").await;
    }

    // In a terminal without pictures, there is still the sound.
    bob.press("esc");
    send(&mut alice, &[file("eclairs.mp4")]).await;
    bob.no_pictures();
    bob.see("eclairs.mp4 ·").await;
    bob.press("esc up v");
    bob.see("il n'y a que le son").await;
    hears(&mut bob, "le bip sans images").await;
    assert_eq!(bob.pictures(), 0);
}

/// What a film and a song look like, for the documentation.
pub async fn shots(alice: &mut Person, bob: &mut Person) {
    send(alice, &[file("eclairs.mp4"), file("pochette.mp3")]).await;
    bob.see("pochette.mp3 · ").await;
    bob.press("esc up v");
    bob.see("160 × 90").await;
    bob.wait(700).await;
    bob.shot("video");
    bob.press("n");
    bob.see("Deux notes").await;
    bob.wait(500).await;
    bob.shot("chanson");
    bob.press("esc");
}
