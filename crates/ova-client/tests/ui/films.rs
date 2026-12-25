//! Cameras and screens in calls: shown to oneself first, then to the others.

use ova_proto::Permissions;
use ova_term::{ImageTier, Rgb};

use crate::calls::{two_people, until};
use crate::cinema::{PORTAL, SCREEN, SECOND, USB, WEBCAM};
use crate::people::{Person, TestServer};
use crate::servers::{found, join};

/// Alice and Bob, in a call.
async fn talking(server: &TestServer) -> (Person, Person) {
    let (mut alice, mut bob) = two_people(server).await;
    alice.press("f8");
    bob.see("vous appelle").await;
    bob.press("f8");
    alice.see("2 en appel").await;
    bob.see("2 en appel").await;
    (alice, bob)
}

/// Whether a person sees a film whose left side has this colour, or the right one if
/// it is a mirror.
fn sees(p: &mut Person, color: Rgb, mirrored: bool) -> bool {
    p.screen();
    let near = |a: Rgb, b: Rgb| {
        let far = |a: u8, b: u8| a.abs_diff(b) > 40;
        !(far(a.r, b.r) || far(a.g, b.g) || far(a.b, b.b))
    };
    p.films().iter().any(|(left, right)| {
        let (color_side, black_side) = if mirrored {
            (*right, *left)
        } else {
            (*left, *right)
        };
        near(color_side, color) && near(black_side, Rgb::new(0, 0, 0))
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_camera_is_seen_by_its_owner_first() {
    let server = TestServer::start();
    let (mut alice, mut bob) = talking(&server).await;

    // A dialog, with a picture in it: hers alone.
    alice.press("f6");
    alice.see("Webcam intégrée").await;
    until(&mut [&mut alice], "elle se voit", |p| {
        sees(p[0], WEBCAM.2, true)
    })
    .await;
    alice.see("reste sur votre ordinateur").await;
    bob.press("f4");
    bob.wait(300).await;
    let screen = bob.screen();
    assert!(
        !screen.contains("montre") && bob.films().is_empty(),
        "{screen}"
    );
    assert!(!alice.screen().contains("· caméra"), "{}", alice.screen());

    // The other camera, then not as in a mirror.
    alice.press("right");
    alice.see("Caméra USB").await;
    until(&mut [&mut alice], "l'autre caméra", |p| {
        sees(p[0], USB.2, true) && p[0].cinema.at_work() == ["usb"]
    })
    .await;
    alice.press("m");
    until(&mut [&mut alice], "sans miroir", |p| {
        sees(p[0], USB.2, false)
    })
    .await;

    // Shared: Bob sees it the right way round, and she knows it is seen.
    alice.press("enter");
    until(&mut [&mut alice, &mut bob], "Bob voit Alice", |p| {
        sees(p[1], USB.2, false) && p[0].screen().contains("· caméra")
    })
    .await;
    until(&mut [&mut alice], "elle se voit parmi les autres", |p| {
        sees(p[0], USB.2, false) && p[0].screen().contains("Alice (vous)")
    })
    .await;

    // A single key stops it, and the camera is let go.
    alice.press("f6");
    alice.see("Votre caméra n'est plus partagée").await;
    until(
        &mut [&mut alice, &mut bob],
        "plus personne ne la voit",
        |p| {
            p[1].screen();
            p[1].films().is_empty() && p[0].cinema.at_work().is_empty()
        },
    )
    .await;

    // Next time, it is the camera she chose.
    alice.press("f6");
    alice.see("Caméra USB").await;
    let written = std::fs::read_to_string(alice.files().config).unwrap();
    assert!(written.contains("camera = \"usb\""), "{written}");
    assert!(written.contains("mirror = false"), "{written}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_mind_shows_nothing() {
    let server = TestServer::start();
    let (mut alice, mut bob) = talking(&server).await;
    // Closed by Escape, by the same key, by the other one, by the end of the call.
    for keys in ["esc", "f6", "f7", "f8"] {
        alice.press("f6");
        until(&mut [&mut alice], "elle se voit", |p| {
            sees(p[0], WEBCAM.2, true)
        })
        .await;
        alice.press(keys);
        alice.not_see("Montrer votre caméra").await;
        until(&mut [&mut alice], "la caméra est rendue", |p| {
            !p[0].cinema.at_work().contains(&"webcam")
        })
        .await;
        if keys == "f7" {
            alice.see("Écran entier").await;
            alice.press("esc");
        }
    }
    bob.see("1 en appel").await;
    let screen = bob.screen();
    assert!(!screen.contains("montre"), "{screen}");
    alice.press("f6");
    alice.see("Vous n'êtes dans aucun appel").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screen_takes_most_of_the_room() {
    let server = TestServer::start();
    let (mut alice, mut bob) = talking(&server).await;
    alice.press("f7");
    alice.see("Écran entier").await;
    alice.press("right");
    until(&mut [&mut alice], "le deuxième écran", |p| {
        sees(p[0], SECOND.2, false)
    })
    .await;
    alice.press("left");
    until(&mut [&mut alice], "le premier", |p| {
        sees(p[0], SCREEN.2, false)
    })
    .await;
    alice.press("enter");
    // Bob was reading: he is told, and goes there.
    bob.see("Alice montre son écran · F4 : regarder").await;
    assert!(bob.screen().contains("coucou"));
    assert!(bob.films().is_empty());
    bob.press("f4");
    until(&mut [&mut alice, &mut bob], "Bob voit l'écran", |p| {
        sees(p[1], SCREEN.2, false)
    })
    .await;
    let screen = bob.screen();
    assert!(screen.contains("Écran · Alice"), "{screen}");
    assert!(screen.contains("Bob (vous)"), "{screen}");
    let small = bob.largest_picture();

    // To the whole window: nothing else is left but who it is, and what others hear.
    bob.press("ctrl+z f");
    bob.not_see("Bob (vous)").await;
    let large = bob.largest_picture();
    assert!(large.w > small.w + 20, "{small:?} {large:?}");
    let last = bob.line(-1);
    assert!(last.contains("Écran · Alice"), "{last}");
    assert!(last.contains("micro ouvert"), "{last}");
    bob.press("esc");
    bob.see("Bob (vous)").await;
    // Going elsewhere leaves it too.
    bob.press("ctrl+z f");
    bob.not_see("Bob (vous)").await;
    bob.press("ctrl+s");
    bob.see("Bob (vous)").await;
    assert!(bob.is_writing());
    bob.press("ctrl+z");

    // He chooses to see Bob larger, then comes back to his message.
    bob.press("down enter");
    bob.wait(100).await;
    bob.press("esc esc");
    bob.write("je vois");
    bob.see("› je vois").await;
    // Whatever is written behind the call is announced.
    crate::talk::say(&mut alice, "et là ?").await;
    bob.see("Alice : et là ?").await;
    bob.see("1 nouveau message · F4 : lire").await;
    bob.press("f4");
    bob.see("et là ?").await;
    until(&mut [&mut bob], "plus de film", |p| {
        p[0].screen();
        p[0].films().is_empty()
    })
    .await;
    // What had the whole window comes to its end: the others are there again.
    bob.press("f4 ctrl+z up f");
    bob.see("Écran · Alice").await;
    assert!(!bob.screen().contains("Bob (vous)"));
    alice.press("f7");
    bob.see("Bob (vous)").await;
    assert!(bob.line(0).contains("MESSAGES"), "{}", bob.line(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_others_see_and_hear_is_always_in_sight() {
    let server = TestServer::start();
    let (mut alice, _bob) = talking(&server).await;
    alice.press("f6");
    until(&mut [&mut alice], "elle se voit", |p| {
        sees(p[0], WEBCAM.2, true)
    })
    .await;
    alice.press("enter");
    let told = |line: &str| line.contains("micro ouvert · caméra");
    alice
        .until("dans le titre", |s| s.lines().next().is_some_and(told))
        .await;
    // Whatever is open, and in a narrow window where there is no title.
    for (w, h) in [(110, 32), (80, 24), (50, 16)] {
        alice.resize(w, h);
        for keys in ["ctrl+s", "ctrl+q", "f1", "esc ctrl+k", "esc ctrl+s"] {
            alice.press(keys);
            assert!(told(&alice.line(0)), "{w} {keys}\n{}", alice.screen());
        }
    }
    // Elsewhere, with the place.
    alice.resize(110, 32);
    found(&mut alice, "Les copains").await;
    alice.see("Écrire dans general").await;
    let title = alice.line(0);
    assert!(
        title.contains("general") && title.contains("♪ Bob · "),
        "{title}"
    );
    assert!(told(&title), "{title}");
    alice.press("f7");
    until(&mut [&mut alice], "elle voit son écran", |p| {
        sees(p[0], SCREEN.2, false)
    })
    .await;
    alice.press("enter");
    alice.see("micro ouvert · caméra · écran").await;
    // At every width, whichever part the keyboard is in; in shorter words where there is
    // no room at all.
    for w in 24..=130 {
        alice.resize(w, 20);
        for keys in ["ctrl+d", "ctrl+q", "ctrl+s"] {
            alice.press(keys);
            let first = alice.line(0);
            let whole = first.contains("micro ouvert · caméra · écran");
            let short = w <= 32 && first.contains("micro · cam · écran");
            assert!(whole || short, "{w} {keys}\n{}", alice.screen());
        }
    }
    // Nor do suggestions hide it, however low the window; the current one is in sight.
    alice.write(":an");
    for h in 6..=20 {
        alice.resize(60, h);
        for _ in 0..8 {
            alice.press("down");
            let first = alice.line(0);
            assert!(
                first.contains("micro ouvert · caméra · écran"),
                "{h} {first}"
            );
            assert!(alice.marked().contains("an"), "{h}\n{}", alice.screen());
        }
    }
    alice.press("esc ctrl+u f5");
    alice.see("micro coupé · caméra · écran").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_system_asks_what_to_show() {
    let server = TestServer::start();
    let (mut alice, mut bob) = talking(&server).await;
    alice.cinema.ask();
    alice.press("f7");
    alice.see("dans la fenêtre que votre bureau ouvre").await;
    // Nothing to share yet.
    alice.press("enter");
    alice.wait(100).await;
    assert!(alice.screen().contains("Montrer votre écran"));

    alice.cinema.answer(false);
    alice.see("Rien de choisi").await;
    alice.cinema.ask();
    alice.press("r");
    alice.see("dans la fenêtre que votre bureau ouvre").await;
    alice.cinema.answer(true);
    until(&mut [&mut alice], "elle voit son écran", |p| {
        sees(p[0], PORTAL.2, false)
    })
    .await;
    alice.press("enter");
    bob.see("Alice montre son écran").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_camera_pulled_out() {
    let server = TestServer::start();
    let (mut alice, mut bob) = talking(&server).await;
    alice.cinema.unplug("webcam");
    alice.cinema.unplug("usb");
    alice.press("f6");
    alice.see("Aucune caméra trouvée").await;
    alice.press("enter");
    alice.see("r : réessayer").await;
    alice.cinema.plug();
    alice.press("r");
    until(&mut [&mut alice], "elle se voit", |p| {
        sees(p[0], WEBCAM.2, true)
    })
    .await;
    // Pulled out before being shown.
    alice.cinema.unplug("webcam");
    alice.see("ébranchée").await;
    alice.press("right");
    until(&mut [&mut alice], "l'autre", |p| sees(p[0], USB.2, true)).await;
    alice.press("enter");
    bob.see("Alice montre sa caméra").await;
    bob.press("f4");
    until(&mut [&mut alice, &mut bob], "Bob la voit", |p| {
        sees(p[1], USB.2, false)
    })
    .await;
    // Then while others see it.
    alice.cinema.unplug("usb");
    alice.see("Votre caméra ne se voit plus : débranchée").await;
    until(
        &mut [&mut alice, &mut bob],
        "il ne reste que son nom",
        |p| {
            p[1].screen();
            p[1].films().is_empty()
        },
    )
    .await;
    bob.see("2 en appel").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_film_survives_a_break_of_the_network() {
    let mut server = TestServer::start();
    let (mut alice, mut bob) = talking(&server).await;
    alice.press("f6");
    until(&mut [&mut alice], "elle se voit", |p| {
        sees(p[0], WEBCAM.2, true)
    })
    .await;
    alice.press("enter");
    bob.press("f4");
    until(&mut [&mut alice, &mut bob], "Bob la voit", |p| {
        sees(p[1], WEBCAM.2, false)
    })
    .await;
    server.stop().await;
    alice.see("Hors ligne").await;
    bob.see("Hors ligne").await;
    // The call will go on by itself: what she shows then is known meanwhile, everywhere.
    for (w, h) in [(110, 32), (50, 16)] {
        alice.resize(w, h);
        for keys in ["ctrl+q", "f1", "esc ctrl+s", "f4 ctrl+z f", "esc f4"] {
            alice.press(keys);
            let first = alice.line(0);
            let cut_off = first.contains("○ Hors ligne") || first.contains("○ Connexion…");
            let on = first.contains("micro ouvert · caméra");
            assert!(cut_off && on, "{w} {keys} : {first}");
        }
    }
    alice.resize(110, 32);
    server.resume();
    until(
        &mut [&mut alice, &mut bob],
        "tout le monde est revenu",
        |p| p.iter_mut().all(|p| p.screen().contains("2 en appel")),
    )
    .await;
    // What Bob sees now is recent: it says so when it is not.
    alice.wait(100).await;
    until(&mut [&mut alice, &mut bob], "Bob la voit encore", |p| {
        let screen = p[1].screen();
        sees(p[1], WEBCAM.2, false) && !screen.contains("réseau lent")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_better_picture_costs_more() {
    let server = TestServer::start();
    let (mut alice, mut bob) = talking(&server).await;
    alice.press("f6");
    alice.see("Normale · 640 × 360").await;
    alice.press("up");
    alice.see("Haute · 1280 × 720").await;
    until(&mut [&mut alice], "la caméra suit", |p| {
        p[0].cinema.width() == 1280 && sees(p[0], WEBCAM.2, true)
    })
    .await;
    alice.press("enter");
    bob.press("f4");
    until(&mut [&mut alice, &mut bob], "Bob la voit", |p| {
        sees(p[1], WEBCAM.2, false)
    })
    .await;
    // While it is shown too, from the menu of her own tile.
    alice.press("tab space");
    alice.see("Arrêter ma caméra").await;
    alice.press("q");
    alice.see("Haute · 1280 × 720 · 1800 kbit/s ✓").await;
    alice.press("1");
    until(&mut [&mut alice, &mut bob], "la caméra suit", |p| {
        p[0].cinema.width() == 320 && sees(p[1], WEBCAM.2, false)
    })
    .await;
}

/// Alice gives everyone the right to show things in calls, or takes it back.
async fn turn_right_over(alice: &mut Person) {
    alice.go("> rôles");
    alice.see("@everyone").await;
    alice.press("down enter e");
    let chosen = |screen: &str| {
        let mut lines = screen.lines().filter(|l| l.contains("] Partager"));
        lines.any(|l| l.contains("› ["))
    };
    for _ in 0..20 {
        if chosen(&alice.screen()) {
            break;
        }
        alice.press("tab");
    }
    assert!(chosen(&alice.screen()), "{}", alice.screen());
    alice.press("space enter");
    for _ in 0..20 {
        if alice.screen().contains("Enregistrer") {
            alice.press("enter");
            alice.calm().await;
        }
    }
    assert!(
        !alice.screen().contains("Enregistrer"),
        "{}",
        alice.screen()
    );
    alice.press("esc");
    alice.calm().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_may_not_show_anything() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Les copains").await;
    join(&mut bob, &code).await;
    alice.go("nouveau salon");
    alice.see("Genre").await;
    alice.write("papote");
    alice.press("enter right enter enter");
    alice.calm().await;
    alice.go("papote");
    alice.press("f8");
    alice.see("1 en appel").await;
    turn_right_over(&mut alice).await;

    bob.see("papote").await;
    bob.go("papote");
    bob.press("f8");
    bob.see("2 en appel").await;
    bob.press("f6");
    bob.see("Vous ne pouvez rien montrer dans ce salon").await;
    assert!(bob.cinema.at_work().is_empty());

    turn_right_over(&mut alice).await;
    bob.may(Permissions::VIDEO).await;
    bob.press("f6");
    until(&mut [&mut bob], "il se voit", |p| {
        sees(p[0], WEBCAM.2, true)
    })
    .await;
    bob.press("enter");
    alice.press("f4");
    until(&mut [&mut alice, &mut bob], "Alice le voit", |p| {
        sees(p[0], WEBCAM.2, false)
    })
    .await;
    // Taken back while he shows himself: his camera is let go.
    turn_right_over(&mut alice).await;
    until(&mut [&mut alice, &mut bob], "plus rien", |p| {
        p[1].cinema.at_work().is_empty() && {
            p[0].screen();
            p[0].films().is_empty()
        }
    })
    .await;
    bob.see("2 en appel").await;
    assert!(!bob.screen().contains("· caméra"), "{}", bob.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_without_pictures() {
    let server = TestServer::start();
    let (mut alice, mut bob) = talking(&server).await;
    alice.no_pictures();
    alice.press("f6");
    alice.see("les autres la verront").await;
    alice.press("enter");
    bob.press("f4");
    until(&mut [&mut alice, &mut bob], "Bob la voit", |p| {
        sees(p[1], WEBCAM.2, false)
    })
    .await;
    alice.see("vidéo ✗ dans ce terminal").await;
    // In a terminal that only knows colours, films are made of characters.
    bob.tier(ImageTier::HalfBlock);
    until(&mut [&mut alice, &mut bob], "des demi-blocs", |p| {
        sees(p[1], WEBCAM.2, false)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "makes the pictures of the documentation"]
async fn gallery() {
    let server = TestServer::start();
    let (mut alice, mut bob) = two_people(&server).await;
    let mut carole = server.person("carole", "Carole").await;
    let code = found(&mut alice, "Les copains").await;
    join(&mut bob, &code).await;
    join(&mut carole, &code).await;
    alice.go("nouveau salon");
    alice.see("Genre").await;
    alice.write("papote");
    alice.press("enter right enter enter");
    alice.calm().await;
    for p in [&mut alice, &mut bob, &mut carole] {
        p.see("papote").await;
        p.go("papote");
        p.press("f8");
        p.see("micro ouvert").await;
    }
    alice.wait(5200).await;
    alice.press("f6");
    until(&mut [&mut alice], "elle se voit", |p| {
        sees(p[0], WEBCAM.2, true)
    })
    .await;
    alice.shot("partager-camera");
    alice.press("enter");
    bob.press("f4");
    bob.press("f6");
    bob.see("Webcam").await;
    bob.press("right");
    until(&mut [&mut bob], "il se voit", |p| sees(p[0], USB.2, true)).await;
    bob.press("enter");
    alice.studio.speak(true);
    until(
        &mut [&mut alice, &mut bob, &mut carole],
        "Bob voit Alice",
        |p| {
            sees(p[1], WEBCAM.2, false)
                && sees(p[1], USB.2, true)
                && p[1].screen().contains("▸ Alice")
        },
    )
    .await;
    bob.wait(5200).await;
    bob.shot("appel");
    carole.press("f7");
    until(&mut [&mut carole], "elle voit son écran", |p| {
        sees(p[0], SCREEN.2, false)
    })
    .await;
    carole.shot("partager-ecran");
    carole.press("enter");
    until(&mut [&mut carole, &mut bob], "l'écran de Carole", |p| {
        sees(p[1], SCREEN.2, false)
    })
    .await;
    bob.press("tab");
    bob.shot("appel-ecran");
    bob.press("space");
    bob.shot("appel-menu");
    bob.press("esc f");
    bob.shot("appel-plein");
    bob.press("esc f4");
    bob.shot("appel-messages");
}
