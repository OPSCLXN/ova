//! What one can set, and small windows.

use ova_client::app::Effect;
use ova_client::Config;

use crate::people::TestServer;
use crate::talk::{say, write_to};

#[tokio::test(flavor = "multi_thread")]
async fn preferences_are_kept() {
    let server = TestServer::start();
    let mut p = server.person("alice", "Alice").await;
    p.go("réglages");
    p.see("Thème : ‹ sombre ›").await;
    p.press("right down right down down right");
    p.see("‹ clair ›").await;
    p.press("tab tab tab");
    p.write("/dossier/qui/manque");
    p.press("enter");
    p.see("Ce dossier n'existe pas").await;
    p.press("ctrl+u enter");
    p.see("Réglages enregistrés").await;
    let c = Config::load(&p.files().config).unwrap();
    assert_eq!(c.palette(), ova_ui::Theme::by_name("clair").unwrap());
    assert!(p.effects.iter().any(|e| matches!(e, Effect::Images(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_can_be_changed() {
    let server = TestServer::start();
    let mut p = server.person("alice", "Alice").await;
    p.go("changer les touches");
    p.write("aide");
    p.press("enter");
    p.see("Appuyez sur la touche voulue").await;
    p.write("a");
    p.see("sert à écrire").await;
    p.press("ctrl+g");
    p.see("Ctrl+G").await;
    p.press("esc");
    p.press("f1");
    p.wait(50).await;
    assert!(!p.screen().contains("Partout"));
    p.press("ctrl+g");
    p.see("Partout").await;
    p.press("esc");

    let mut p = p.restart().await;
    p.app.start(None);
    p.see("Bienvenue").await;
    p.press("ctrl+g");
    p.see("Partout").await;
    p.press("esc");
    p.go("changer les touches");
    p.write("habituelles");
    p.press("enter esc f1");
    p.see("Partout").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn windows_of_all_sizes() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    say(&mut alice, "un message assez long pour prendre plusieurs lignes dans une fenêtre étroite, avec du **gras** et un lien https://exemple.fr/tres/long/chemin/qui/ne/tient/pas").await;
    bob.see("Alice : un message").await;
    bob.press("ctrl+n");
    bob.see("un message").await;
    for (w, h) in [
        (1, 1),
        (10, 3),
        (24, 6),
        (40, 12),
        (63, 20),
        (80, 24),
        (300, 90),
    ] {
        bob.resize(w, h);
        for keys in [
            "tab", "tab", "tab", "f2", "f3", "f1", "esc", "ctrl+k", "down", "esc", "up", "space",
            "esc", "esc", "ctrl+o", "esc",
        ] {
            bob.press(keys);
        }
    }
    // On a narrow one, one thing at a time.
    bob.resize(40, 14);
    bob.press("esc esc");
    bob.see("Écrire à Alice").await;
    assert!(!bob.screen().contains("MESSAGES"));
    bob.press("f2");
    bob.see("MESSAGES").await;
    assert!(!bob.screen().contains("Écrire à Alice"));
    bob.press("enter");
    bob.see("Écrire à Alice").await;
}
