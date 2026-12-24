//! What the menus offer and the other tests do not go through: the account,
//! people, a server and the order of what it holds.

use ova_client::app::Effect;
use ova_term::Size;

use crate::people::{Person, TestServer, PASSWORD};
use crate::servers::{found, join};
use crate::talk::{say, write_to};

/// Log in from another device.
async fn another_device(server: &TestServer, handle: &str, password: &str) -> Person {
    let mut p = Person::new(Size::new(100, 30));
    p.app.start(Some(server.link()));
    p.see("Adresse e-mail").await;
    p.write(&format!("{handle}@exemple.fr"));
    p.press("enter");
    p.write(password);
    p.press("enter");
    p
}

#[tokio::test(flavor = "multi_thread")]
async fn the_identity_of_a_server_is_passed_on() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    alice.go("identité de ce serveur");
    alice.see("Identité du serveur").await;
    let print = server.identity.fingerprint().grouped();
    alice.see(&print[..4].join(" ")).await;
    alice.see(&print[12..].join(" ")).await;
    alice.press("c");
    alice.see("Lien copié").await;
    let link = Effect::Copy(server.link().link());
    assert!(alice.effects.contains(&link), "{:?}", alice.effects);
    alice.press("esc");
    alice.not_see("Identité du serveur").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_and_a_password_are_changed() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut bob, "alice", "Alice").await;
    let mut phone = another_device(&server, "alice", PASSWORD).await;
    phone.see("Bienvenue, Alice").await;

    alice.go("changer de nom affiché");
    alice.see("Nom affiché").await;
    alice.press("ctrl+u enter");
    alice.see("doit faire 1 à 40 caractères").await;
    alice.write("Alice Martin");
    alice.press("enter");
    alice.see("Nom enregistré").await;
    bob.see("Écrire à Alice Martin").await;

    alice.go("changer de mot de passe");
    alice.see("Vos autres appareils seront déconnectés").await;
    alice.write("je ne sais plus");
    alice.press("enter");
    alice.write("un nouveau mot de passe");
    alice.press("enter");
    alice.write("un nouveau mot de passé");
    alice.press("enter");
    alice.see("ne sont pas les mêmes").await;
    alice.press("ctrl+u");
    alice.write("un nouveau mot de passe");
    alice.press("enter");
    alice.see("incorrect").await;
    // The keyboard is where the mistake is, the rest is still there.
    alice.press("ctrl+u");
    alice.write(PASSWORD);
    alice.press("enter enter enter");
    alice.see("Mot de passe changé").await;
    phone.see("Votre session est terminée").await;

    let mut late = another_device(&server, "alice", PASSWORD).await;
    late.see("incorrect").await;
    let mut phone = another_device(&server, "alice", "un nouveau mot de passe").await;
    phone.see("Bienvenue, Alice Martin").await;
    // The device that changed it stays.
    write_to(&mut alice, "bob", "Bob").await;
    say(&mut alice, "toujours là").await;
    bob.see("toujours là").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn everything_about_someone() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Club").await;
    join(&mut bob, &code).await;
    bob.go("mon pseudo ici");
    bob.see("Pseudo sur Club").await;
    bob.write("Trésorier");
    bob.press("enter");
    alice.see("Trésorier").await;
    alice.see("EN LIGNE 2/2").await;

    // From the list of members, then from their profile.
    alice.go("> membres");
    alice.write("bob");
    alice.press("enter p");
    alice.see("● en ligne").await;
    alice.see("@bob").await;
    alice.see("Ici : Trésorier").await;
    alice.see("En commun : Club").await;
    alice.press("m");
    alice.press("esc esc");
    alice.see("@bob").await;
    say(&mut alice, "où en sont les comptes ?").await;
    bob.see("@bob où en sont").await;

    // Write to them: the conversation is begun, then found again.
    alice.go("> membres");
    alice.write("bob");
    alice.press("enter e");
    alice.press("esc esc");
    alice.see("Écrire à Bob").await;
    say(&mut alice, "en privé").await;
    bob.unread(1).await;
    alice.go("# general");
    alice.see("Écrire dans general").await;
    alice.go("@ écrire à bob");
    alice.see("Écrire à Bob").await;
    alice.see("en privé").await;
    // From the conversation too.
    alice.go("profil de bob");
    alice.see("● en ligne").await;
    alice.press("esc");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_and_its_channels_from_their_lists() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Club").await;
    join(&mut bob, &code).await;

    alice.go("renommer le serveur");
    alice.see("Renommer le serveur").await;
    alice.press("ctrl+u");
    alice.write("Le grand club");
    alice.press("enter");
    alice.see("Serveur renommé").await;
    bob.see("▾ Le grand club").await;

    alice.go("salons");
    alice.see("Salons de Le grand club").await;
    alice.press("enter");
    alice.see("Nouveau salon").await;
    alice.write("musique");
    alice.press("enter right enter enter");
    alice.see("Salon « musique » créé").await;
    alice.write("musi");
    alice.see("♪ musique").await;
    alice.press("enter");
    alice.see("Démarrer un appel").await;
    alice.press("o");
    alice.press("esc esc");
    alice.see("Écrire dans musique").await;
    // Whoever may not manage them only opens them.
    bob.see("musique").await;
    bob.go("salons");
    bob.see("Salons de Le grand club").await;
    assert!(!bob.screen().contains("+ Nouveau salon"));
    bob.write("general");
    bob.press("enter");
    bob.see("Ouvrir").await;
    let screen = bob.screen();
    assert!(!screen.contains("Supprimer le salon"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn roles_in_order_and_rights_of_one_person() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let mut carole = server.person("carole", "Carole").await;
    let code = found(&mut alice, "Club").await;
    join(&mut bob, &code).await;
    join(&mut carole, &code).await;
    alice.see("EN LIGNE 3/3").await;

    alice.go("> rôles");
    for name in ["Anciens", "Bureau"] {
        alice.see("+ Nouveau rôle").await;
        alice.press("home enter");
        alice.see("Couleur").await;
        alice.write(name);
        while alice.screen().contains("Couleur") {
            alice.press("enter");
            alice.wait(30).await;
        }
        alice.see(name).await;
    }
    let order = |s: &str| s.find("Bureau").zip(s.find("Anciens"));
    let above = |s: &str| order(s).is_some_and(|(bureau, anciens)| bureau < anciens);
    let first = above(&alice.screen());
    // Each move is seen at once, and undone by the opposite one.
    alice.write("anciens");
    let (one, other) = if first { ("h", "b") } else { ("b", "h") };
    for (key, wanted) in [(one, !first), (other, first)] {
        alice.press("enter");
        alice.see("Placer plus").await;
        alice.press(key);
        alice.press("ctrl+u");
        alice.until("l'autre ordre", |s| above(s) == wanted).await;
        alice.write("anciens");
    }
    alice.press("enter x");
    alice.see("Supprimer ce rôle ?").await;
    alice.press("left enter");
    alice.see("Rôle « Anciens » supprimé").await;
    alice.press("esc");

    // One person in particular may not write there; the others may.
    alice.go("droits dans ce salon");
    alice.see("everyone").await;
    alice.write("une personne");
    alice.press("enter");
    alice.see("Droits particuliers dans").await;
    alice.write("bob");
    alice.press("enter");
    alice.see("Écrire des messages : ‹ comme ailleurs ›").await;
    alice.press("down right right");
    alice.see("Écrire des messages : ‹ non ›").await;
    while !alice.screen().contains("Droits enregistrés") {
        alice.press("enter");
        alice.wait(30).await;
    }
    bob.see("Vous ne pouvez pas écrire ici").await;
    carole.wait(100).await;
    assert!(carole.screen().contains("Écrire dans general"));
    // As anywhere else again: nothing particular is left.
    alice.press("ctrl+u");
    alice.see("−écrire des messages").await;
    alice.write("bob");
    alice.press("enter");
    alice.see("Écrire des messages : ‹ non ›").await;
    alice.press("down left left");
    alice.see("Écrire des messages : ‹ comme ailleurs ›").await;
    while alice.screen().contains("‹ comme ailleurs ›") {
        alice.press("enter");
        alice.wait(30).await;
    }
    alice.press("ctrl+u");
    alice.not_see("−écrire des messages").await;
    alice.see("1/3").await; // two roles and the way to add someone
    bob.see("Écrire dans general").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_new_is_marked_as_read() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let mut carole = server.person("carole", "Carole").await;
    write_to(&mut bob, "alice", "Alice").await;
    say(&mut bob, "un").await;
    say(&mut bob, "deux").await;
    write_to(&mut carole, "alice", "Alice").await;
    say(&mut carole, "trois").await;
    alice.unread(3).await;

    // One conversation, from its menu; then everything.
    alice.press("space");
    alice.see("Marquer comme lu").await;
    alice.press("l");
    alice
        .until("une conversation lue", |s| !s.contains("Marquer"))
        .await;
    let left = if alice.screen().contains(" 2 ") { 2 } else { 1 };
    alice.unread(left).await;
    alice.go("tout marquer comme lu");
    alice.see("Tout est marqué comme lu").await;
    alice.unread(0).await;
    alice.go("tout marquer comme lu");
    alice.see("Tout est déjà lu").await;
    // It is known everywhere.
    let mut phone = another_device(&server, "alice", PASSWORD).await;
    phone.see("Bob").await;
    phone.unread(0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_changes_its_name() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    alice.go("créer un groupe");
    alice.see("séparés par des virgules").await;
    alice.write("bob");
    alice.press("enter");
    alice.write("Vacances");
    alice.press("enter");
    alice.see("Écrire à Vacances").await;
    bob.see("Vacances").await;
    alice.go("renommer le groupe");
    alice.see("Renommer le groupe").await;
    alice.press("ctrl+u");
    alice.see("laisser vide").await;
    alice.write("Rentrée");
    alice.press("enter");
    alice.see("Écrire à Rentrée").await;
    bob.see("Rentrée").await;
    alice.go("renommer le groupe");
    alice.press("ctrl+u enter");
    alice.see("Écrire à Bob").await;
    bob.not_see("Rentrée").await;
    bob.see("Alice").await;
}
