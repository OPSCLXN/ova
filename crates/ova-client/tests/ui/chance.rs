//! Keys pressed at random during a call, in windows of all sizes, while the other one comes
//! and goes and the network breaks: nothing else does, and not one screen fails to say what
//! is open on this computer. [`Person::screen`] looks at each.
//!
//! What is pressed depends on `OVA_KEYS`, a number; what it finds, a little on the machine.

use crate::calls::two_people;
use crate::people::{Person, TestServer};
use crate::servers::{found, join};
use crate::storm::Dice;

/// How many keys are pressed.
const KEYS: usize = 600;

/// Those that are, some more often than others.
const KEYBOARD: &str = "ctrl+z ctrl+q ctrl+s ctrl+d ctrl+z ctrl+q ctrl+s ctrl+d ctrl+k ctrl+k \
    ctrl+n ctrl+a ctrl+c ctrl+u ctrl+w ctrl+x ctrl+j alt+z alt+y alt+up alt+down \
    f1 f2 f3 f4 f4 f5 f6 f6 f7 f7 f9 tab tab shift+tab up up up down down down down left \
    right left right home end pageup pagedown enter enter enter enter enter esc esc esc esc \
    space space space space delete backspace f f f a v m r e p c i n 1 3 5 9 @ @ : : b g o s x";

/// What chance alone would seldom do: watch one film in the whole window, the last one being
/// the screen of the other one if they share it.
const LOOKS: [&str; 4] = [
    "esc esc esc esc ctrl+z f",
    "esc esc esc esc f4 ctrl+z f",
    "esc esc esc esc ctrl+z right right f",
    "esc esc esc esc ctrl+z right right enter",
];

/// What the other one does meanwhile: show things, stop, hang up.
const OTHER: [&str; 10] = [
    "f7", "enter", "enter", "f7", "enter", "enter", "f6", "enter", "enter", "f8",
];

/// Whether this one is in a call.
fn is_calling(person: &Person) -> bool {
    let microphones = person.studio.at_work();
    microphones.iter().any(|id| id.starts_with("micro"))
}

/// Something to press for as long as it lasts.
async fn press_anything(
    server: &mut TestServer,
    alice: &mut Person,
    bob: &mut Person,
    dice: &mut Dice,
) {
    let keys: Vec<&str> = KEYBOARD.split_whitespace().collect();
    let (mut silent, mut broken) = (0, 0);
    for _ in 0..KEYS {
        match broken {
            0 if dice.throw(400) == 0 => {
                server.stop().await;
                broken = 40;
            }
            0 => {}
            1 => {
                server.resume();
                broken = 0;
            }
            _ => broken -= 1,
        }
        if dice.throw(10) == 0 {
            bob.press(if is_calling(bob) {
                dice.pick(&OTHER).unwrap()
            } else {
                "f8"
            });
        }
        if dice.throw(40) == 0 {
            alice.press(dice.pick(&LOOKS).unwrap());
        }
        if dice.throw(20) == 0 {
            let (w, h) = (24 + dice.throw(130), 6 + dice.throw(40));
            alice.resize(w as u16, h as u16);
        }
        alice.press(dice.pick(&keys).unwrap());
        if alice.app.known().me.is_none() {
            return; // she left the server: from here one could go anywhere
        }
        let screen = alice.screen();
        if screen.contains("╭ Joindre") {
            alice.press("esc"); // these are the files of whoever runs the test
        }
        let away = screen.contains("Hors ligne") || screen.contains("Connexion…");
        if away && broken == 0 {
            alice.wait(50).await; // not to spend all the keys on it
        }
        if dice.throw(5) == 0 {
            alice.wait(2).await;
            bob.take_in();
        }
        // Back in the call, whenever it ended.
        silent = if is_calling(alice) { 0 } else { silent + 1 };
        if silent == 30 {
            alice.press("esc esc esc esc esc");
            alice.go("@ bob");
            alice.press("f8");
            silent = 0;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn whatever_is_pressed_what_is_open_is_said() {
    let seed = std::env::var("OVA_KEYS").ok();
    let seed = seed.and_then(|s| s.parse().ok()).unwrap_or(1);
    println!("OVA_KEYS={seed}");
    let mut dice = Dice(seed);

    let mut server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    alice.press("f8");
    bob.see("vous appelle").await;
    bob.press("f8");
    alice.see("2 en appel").await;
    let code = found(&mut alice, "Club").await;
    join(&mut bob, &code).await;
    press_anything(&mut server, &mut alice, &mut bob, &mut dice).await;
}
