//! The connection: lost, found again, taken away.

use crate::people::TestServer;
use crate::talk::{say, write_to};

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_and_what_was_said_meanwhile() {
    let mut server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    say(&mut alice, "avant").await;
    bob.unread(1).await;
    bob.press("ctrl+n");
    bob.see("Écrire à Alice").await;

    server.stop().await;
    alice.see("Hors ligne").await;
    alice.see("nouvel essai dans").await;
    // Everything is still there, and one can go on writing.
    assert!(alice.screen().contains("avant"));
    alice.write("écrit pendant la coupure");
    alice.press("enter");
    alice.see("il partira au retour").await;
    alice.write("et la suite");
    alice.press("enter");

    server.resume();
    alice.not_see("Hors ligne").await;
    alice.not_see("il partira au retour").await;
    bob.see("écrit pendant la coupure").await;
    bob.see("et la suite").await;
    let screen = bob.screen();
    assert!(screen.find("pendant la coupure") < screen.find("et la suite"));
    assert_eq!(screen.matches("et la suite").count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_disconnected_from_another() {
    let server = TestServer::start();
    let alice = server.person("alice", "Alice").await;
    let mut phone = crate::people::Person::new(ova_term::Size::new(100, 30));
    let mut alice = alice;
    phone.app.start(Some(server.link()));
    phone.see("Adresse e-mail").await;
    phone.write("alice@exemple.fr");
    phone.press("enter");
    phone.write(crate::people::PASSWORD);
    phone.press("enter");
    phone.see("Bienvenue, Alice").await;

    alice.go("appareils connectés");
    alice.see("celui-ci").await;
    alice.see("vu ").await;
    alice.write("vu");
    alice.press("enter");
    alice.see("Déconnecter cet appareil ?").await;
    alice.press("left enter");
    phone.see("Votre session est terminée").await;
    phone.see("Connexion à").await;
    alice.see("0/0").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_say_the_same() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let mut phone = crate::people::Person::new(ova_term::Size::new(60, 20));
    phone.app.start(Some(server.link()));
    phone.see("Adresse e-mail").await;
    phone.write("alice@exemple.fr");
    phone.press("enter");
    phone.write(crate::people::PASSWORD);
    phone.press("enter");
    phone.see("MESSAGES").await;

    write_to(&mut bob, "alice", "Alice").await;
    say(&mut bob, "coucou").await;
    phone.unread(1).await;
    alice.unread(1).await;
    // Read on one, read on the other.
    alice.press("ctrl+n");
    alice.unread(0).await;
    phone.unread(0).await;
    say(&mut alice, "oui ?").await;
    phone.press("home enter");
    phone.see("oui ?").await;
}
