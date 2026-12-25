//! Calls: ringing, talking, being heard or not.

use std::time::Instant;

use crate::people::{Person, TestServer, SOON};
use crate::servers::{found, join};
use crate::talk::write_to;

/// Loudness from which someone is heard.
const HEARD: f32 = 0.35;

/// Let time pass for everyone until `wanted` holds.
pub async fn until(
    people: &mut [&mut Person],
    what: &str,
    wanted: impl Fn(&mut [&mut Person]) -> bool,
) {
    let end = Instant::now() + SOON;
    while !wanted(people) {
        if Instant::now() > end {
            let screens: Vec<String> = people.iter_mut().map(|p| p.screen()).collect();
            panic!("attendu : {what}\n{}", screens.join("\n════════\n"));
        }
        for p in people.iter_mut() {
            p.wait(20).await;
        }
    }
}

/// Alice and Bob, in the same conversation.
pub async fn two_people(server: &TestServer) -> (Person, Person) {
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    crate::talk::say(&mut alice, "coucou").await;
    bob.see("coucou").await;
    (alice, bob)
}

/// Have Alice speak until Bob hears her. His headphones may have been ringing just
/// before: only her voice shows that she speaks.
async fn heard_by_bob(alice: &mut Person, bob: &mut Person) {
    alice.studio.speak(true);
    until(&mut [alice, bob], "Bob entend Alice", |p| {
        p[1].studio.hears() > HEARD && p[1].screen().contains("▸ Alice")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_between_two_people() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;

    // Bob's headphones ring until he answers.
    alice.press("f8");
    alice.see("micro ouvert").await;
    bob.see("♪ Alice vous appelle").await;
    until(&mut [&mut bob], "une sonnerie", |p| {
        p[0].studio.hears() > HEARD
    })
    .await;
    assert_eq!(bob.studio.at_work(), ["casque"], "his microphone is off");
    bob.press("f8");
    bob.see("micro ouvert").await;
    bob.not_see("vous appelle").await;
    until(&mut [&mut bob], "les appareils de Bob", |p| {
        p[0].studio.at_work() == ["casque", "micro"]
    })
    .await;
    alice.see("2 en appel").await;
    alice.wait(800).await;
    bob.wait(800).await;
    assert!(alice.studio.hears() < HEARD, "nobody speaks");

    // Alice speaks: Bob hears her, and both see who is speaking.
    alice.studio.speak(true);
    until(&mut [&mut alice, &mut bob], "Bob entend Alice", |p| {
        p[1].studio.hears() > HEARD
            && p[0].screen().contains("▸ Alice")
            && p[1].screen().contains("▸ Alice")
    })
    .await;
    assert!(alice.studio.hears() < HEARD, "she does not hear herself");

    // With her microphone cut, she is told that nobody hears her.
    alice.press("f5");
    alice.see("micro coupé").await;
    until(&mut [&mut alice, &mut bob], "Bob n'entend plus rien", |p| {
        p[1].studio.hears() < HEARD && p[0].screen().contains("Vous parlez, mais")
    })
    .await;
    bob.see("muet").await;
    assert!(!bob.screen().contains("▸ Alice"));

    // Bob hears nothing by choice, then hears again.
    alice.press("f5");
    until(
        &mut [&mut alice, &mut bob],
        "Bob l'entend à nouveau",
        |p| p[1].studio.hears() > HEARD,
    )
    .await;
    bob.press("f9");
    bob.see("son coupé").await;
    until(&mut [&mut alice, &mut bob], "le silence", |p| {
        p[1].studio.hears() < HEARD
    })
    .await;
    bob.press("f9");
    until(&mut [&mut alice, &mut bob], "le son revient", |p| {
        p[1].studio.hears() > HEARD
    })
    .await;

    // Hanging up lets go of the microphone at once.
    alice.press("f8");
    until(&mut [&mut alice, &mut bob], "Alice a raccroché", |p| {
        p[0].studio.at_work().is_empty() && p[1].studio.hears() < HEARD
    })
    .await;
    bob.see("1 en appel").await;
    assert_eq!(bob.studio.at_work(), ["casque", "micro"]);
    // So does quitting.
    bob.app.finish().await;
    until(&mut [&mut bob], "le micro est rendu", |p| {
        p[0].studio.at_work().is_empty()
    })
    .await;
}

/// Calling is a way to start a conversation, just as writing is.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_before_any_message() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    alice.press("f8");
    bob.see("♪ Alice vous appelle").await;
    bob.press("f8");
    until(&mut [&mut alice, &mut bob], "ils se parlent", |p| {
        p.iter_mut().all(|p| p.screen().contains("2 en appel"))
    })
    .await;
    // The conversation is there for both, with the other's name.
    bob.see("Écrire à Alice").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_nobody_answers() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    alice.press("f8");
    bob.see("♪ Alice vous appelle").await;
    // Ignored: it no longer rings, but the call can still be joined.
    bob.press("esc");
    bob.not_see("vous appelle").await;
    until(&mut [&mut bob], "le silence", |p| {
        p[0].studio.at_work().is_empty() && p[0].studio.hears() < HEARD
    })
    .await;
    bob.go("alice");
    bob.see("en appel · F8 : rejoindre").await;
    alice.press("f8");
    bob.not_see("en appel").await;
    // Given up before an answer: Bob knows who called.
    alice.press("f8");
    bob.see("♪ Alice vous appelle").await;
    alice.press("f8");
    bob.see("Appel manqué de Alice").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_survives_a_break_of_the_network() {
    let mut server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    alice.press("f8");
    bob.see("vous appelle").await;
    bob.press("f8");
    alice.see("2 en appel").await;
    alice.press("f5");
    alice.see("micro coupé").await;
    server.stop().await;
    alice.see("Hors ligne").await;
    server.resume();
    alice.press("f5");
    heard_by_bob(&mut alice, &mut bob).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn choosing_a_microphone_and_trying_it() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    alice.go("réglages du son");
    alice.see("Essayer le micro").await;
    alice.see("‹ celui du système ›").await;
    assert!(alice.studio.at_work().is_empty(), "nothing opens by itself");
    // The second microphone, then the trial.
    alice.press("right right");
    alice.see("‹ Micro USB ›").await;
    alice.press("shift+tab enter");
    alice.see("Arrêter l'essai").await;
    until(&mut [&mut alice], "le micro choisi", |p| {
        p[0].studio.at_work() == ["casque", "micro-usb"]
    })
    .await;
    alice.studio.speak(true);
    until(&mut [&mut alice], "elle s'entend, et voit le niveau", |p| {
        p[0].studio.hears() > HEARD && p[0].screen().contains("▮▮▮▮▮▮")
    })
    .await;
    // Turned all the way down, at once.
    alice.press("tab tab tab tab");
    alice.press(&["left"; 10].join(" "));
    alice.see("Volume des autres : ‹ 0 % ›").await;
    until(&mut [&mut alice], "le silence", |p| {
        p[0].studio.hears() < 0.1
    })
    .await;
    // Leaving puts everything back and lets go of the devices.
    alice.press("esc");
    until(&mut [&mut alice], "le micro est rendu", |p| {
        p[0].studio.at_work().is_empty()
    })
    .await;
    alice.go("réglages du son");
    alice.see("‹ celui du système ›").await;
    alice.press("right right shift+tab shift+tab enter");
    alice.see("Réglages du son enregistrés").await;
    let written = std::fs::read_to_string(alice.files().config).unwrap();
    assert!(written.contains("input = \"micro-usb\""), "{written}");
    assert!(!written.contains("volume"), "{written}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_microphone_pulled_out_during_a_call() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    alice.go("réglages du son");
    alice.see("Essayer le micro").await;
    alice.press("right right shift+tab shift+tab enter");
    alice.see("enregistrés").await;
    alice.press("f8");
    bob.see("vous appelle").await;
    bob.press("f8");
    heard_by_bob(&mut alice, &mut bob).await;
    assert_eq!(alice.studio.at_work(), ["casque", "micro-usb"]);
    // She stops for a moment: what comes next comes from the other microphone.
    alice.studio.speak(false);
    until(&mut [&mut alice, &mut bob], "le silence", |p| {
        p[1].studio.hears() < HEARD && !p[1].screen().contains("▸ Alice")
    })
    .await;
    alice.studio.unplug("micro-usb");
    alice
        .see("Micro choisi introuvable : celui du système est utilisé")
        .await;
    assert_eq!(alice.studio.at_work(), ["casque", "micro"]);
    heard_by_bob(&mut alice, &mut bob).await;
    // Then nothing is left to speak with: the call goes on without her voice.
    alice.studio.unplug("micro");
    alice.see("Micro indisponible").await;
    assert_eq!(alice.studio.at_work(), ["casque"]);
    alice.see("2 en appel").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_is_seen_from_everywhere() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    let code = found(&mut alice, "Club").await;
    join(&mut bob, &code).await;
    bob.press("ctrl+d");
    alice.go("@ bob");
    alice.press("f8");
    bob.see("♪ Alice vous appelle").await;
    // Whichever part the keyboard is in, one at a time or side by side.
    for (w, h) in [(110, 32), (80, 24), (60, 16), (34, 8)] {
        bob.resize(w, h);
        for keys in ["ctrl+d", "ctrl+q", "ctrl+z", "ctrl+s", "f1", "ctrl+k"] {
            bob.press(keys);
            let screen = bob.screen();
            assert!(
                screen.contains("Alice vous appelle"),
                "{w} {keys}\n{screen}"
            );
            if keys.starts_with('f') || keys == "ctrl+k" {
                bob.press("esc");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn how_loud_someone_is() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    alice.press("f8");
    bob.see("vous appelle").await;
    bob.press("f8");
    heard_by_bob(&mut alice, &mut bob).await;
    // From the column: the conversation, then the people in its call.
    bob.press("shift+tab down enter");
    bob.see("Volume (100 %)").await;
    bob.press("v");
    bob.see("Volume de Alice").await;
    bob.press(&["left"; 10].join(" "));
    until(&mut [&mut alice, &mut bob], "tout bas", |p| {
        p[1].studio.hears() < 0.1
    })
    .await;
    // Given up: as before. Chosen: remembered.
    bob.press("esc");
    until(&mut [&mut alice, &mut bob], "comme avant", |p| {
        p[1].studio.hears() > HEARD
    })
    .await;
    bob.press("enter v");
    bob.press(&["left"; 10].join(" "));
    bob.press("enter");
    until(&mut [&mut alice, &mut bob], "tout bas", |p| {
        p[1].studio.hears() < 0.1
    })
    .await;
    bob.press("enter");
    bob.see("Volume (0 %)").await;
    bob.press("esc");
    bob.remembers(|state| !state.servers[0].volumes.is_empty())
        .await;
}
