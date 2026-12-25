//! Talking: direct conversations, groups, history, notifications.

use ova_client::app::Effect;
use ova_proto::MessageTarget;
use ova_server::db::NewMessage;

use crate::people::{Person, TestServer};

/// Open the conversation with someone.
pub async fn write_to(p: &mut Person, handle: &str, name: &str) {
    p.go("écrire à quelqu'un");
    p.see("Son identifiant").await;
    p.write(handle);
    p.press("enter");
    p.see(&format!("Écrire à {name}")).await;
}

/// Send a message.
pub async fn say(p: &mut Person, text: &str) {
    p.write(text);
    p.press("enter");
    p.calm().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;

    write_to(&mut alice, "@Bob", "Bob").await;
    alice.see("Bob — en ligne").await;
    say(&mut alice, "Salut **Bob** !").await;
    bob.see("Alice : Salut Bob !").await; // told, wherever they are
    bob.unread(1).await;
    bob.press("ctrl+n");
    bob.see("Écrire à Alice").await;
    bob.unread(0).await;
    bob.write("Bonj");
    alice.see("Bob écrit…").await;
    bob.write("our");
    bob.press("enter");
    alice.see("Bonjour").await;
    alice.not_see("Bob écrit…").await;

    // Answer the last message.
    alice.press("up");
    assert!(alice.marked().contains("Bonjour"), "{}", alice.marked());
    alice.press("r");
    alice.see("Réponse à Bob").await;
    say(&mut alice, "Ça va ?").await;
    bob.see("Ça va ?").await;
    bob.see("↪").await;

    // Change one's own, with the arrows and the menu.
    alice.press("up space");
    alice.see("Modifier").await;
    alice.press("down enter");
    alice.see("Modification").await;
    alice.write(" Et tes parents ?");
    alice.press("enter");
    alice.not_see("Modification").await;
    bob.see("Ça va ? Et tes parents ?").await;
    bob.see("modifié").await;

    // Delete it, after a question whose usual answer is no.
    alice.press("up d");
    alice.see("Supprimer ce message ?").await;
    alice.press("enter");
    alice.not_see("Supprimer ce message ?").await;
    bob.wait(100).await;
    assert!(bob.screen().contains("Et tes parents"));
    alice.press("d left enter");
    alice.not_see("Et tes parents").await;
    bob.not_see("Et tes parents").await;

    // Bob cannot change what Alice said.
    bob.press("up up");
    let menu = bob.screen();
    assert!(!menu.contains("e : modifier"), "{menu}");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_chosen_is_what_was_seen() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let _carole = server.person("carole", "Carole").await;
    write_to(&mut bob, "alice", "Alice").await;
    say(&mut bob, "Salut").await;
    alice.see("Bob : Salut").await;
    alice.press("ctrl+n");
    alice.unread(0).await;
    write_to(&mut alice, "carole", "Carole").await;
    alice.go("# bob");
    alice.see("Écrire à Bob").await;

    // Carole comes first, until Bob writes, just as Alice presses Enter.
    alice.press("ctrl+k");
    let list = alice.screen();
    let at = |name: &str| list.find(name).unwrap();
    assert!(at("@ Carole") < at("@ Bob"), "{list}");
    alice.look(false);
    say(&mut bob, "Tu viens ?").await;
    alice.blink(300).await;
    alice.press("enter");
    alice.see("Écrire à Carole").await;
    // It was not too soon: that is what comes first now.
    alice.press("ctrl+k");
    let list = alice.screen();
    let at = |name: &str| list.find(name).unwrap();
    assert!(at("@ Bob") < at("@ Carole"), "{list}");
}

#[tokio::test(flavor = "multi_thread")]
async fn unread_until_looked_at() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    write_to(&mut bob, "alice", "Alice").await;

    // Bob has the conversation in front of him, but is elsewhere.
    bob.look(false);
    say(&mut alice, "Tu es là ?").await;
    bob.see("Tu es là ?").await;
    bob.unread(1).await;
    let told = |e: &Effect| matches!(e, Effect::Notify(who, what) if who == "Alice" && what == "Tu es là ?");
    assert!(bob.effects.iter().any(told), "{:?}", bob.effects);
    assert!(bob.effects.contains(&Effect::Bell));
    let title = |e: &Effect| matches!(e, Effect::Title(t) if t == "(1) Alice · Ova");
    assert!(bob.effects.iter().any(title), "{:?}", bob.effects);
    bob.look(true);
    bob.unread(0).await;
    let Some(Effect::Title(title)) = bob
        .effects
        .iter()
        .rev()
        .find(|e| matches!(e, Effect::Title(_)))
    else {
        panic!("a title")
    };
    assert_eq!(title, "Alice · Ova");

    // In front of it, no notification.
    bob.effects.clear();
    say(&mut alice, "Encore moi").await;
    bob.see("Encore moi").await;
    assert!(!bob.effects.iter().any(|e| matches!(e, Effect::Notify(..))));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_history() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    say(&mut alice, "bonjour").await;
    // Said faster than anyone types.
    let (from, to) = (server.id("alice").await, server.id("bob").await);
    let dm = server.db.open_dm_1to1(from, to).await.unwrap();
    for i in 1..=130 {
        let msg = NewMessage {
            target: MessageTarget::Dm(dm),
            author: from,
            body: format!("message numéro {i}."),
            reply_to: None,
            attachments: Vec::new(),
            mentions: Vec::new(),
        };
        let at = 1_760_000_000_000 + i * 60_000;
        server.db.insert_message(msg, at).await.unwrap();
    }
    say(&mut alice, "message numéro 131.").await;
    bob.see("numéro 131").await;
    bob.press("ctrl+n");
    bob.see("message numéro 131.").await;
    bob.see("↑ nouveaux messages").await;
    // Up to the beginning, a page at a time.
    for _ in 0..40 {
        bob.press("pageup");
        bob.wait(10).await;
    }
    bob.see("C'est le début de votre conversation").await;
    bob.see("─ nouveaux messages ─").await;
    bob.not_see("↑ nouveaux messages").await;
    bob.see("message numéro 1.").await;
    bob.see("messages plus récents").await;
    // What arrives does not move what is being read.
    say(&mut alice, "tout dernier").await;
    bob.wait(200).await;
    assert!(bob.screen().contains("message numéro 1."));
    bob.press("esc");
    bob.see("tout dernier").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let mut carole = server.person("carole", "Carole").await;
    alice.go("créer un groupe");
    alice.see("séparés par des virgules").await;
    alice.write("bob, personne");
    alice.press("enter enter");
    alice.see("Personne ne s'appelle @personne").await;
    alice.press("up ctrl+u");
    alice.write("bob");
    alice.press("enter");
    alice.write("Vacances");
    alice.press("enter");
    alice.see("Écrire à Vacances").await;
    bob.see("Vacances").await;

    // Add Carole from the menu of the conversation.
    alice.press("ctrl+q");
    assert!(alice.marked().contains("Vacances"), "{}", alice.marked());
    alice.press("space");
    alice.see("Ajouter quelqu'un").await;
    alice.press("i");
    alice.write("carole");
    alice.press("enter");
    alice.see("Carole est dans le groupe").await;
    carole.see("Vacances").await;
    carole.press("down up enter");
    carole.see("Écrire à Vacances").await;
    carole.see("EN LIGNE 3/3").await;
    say(&mut carole, "Merci @alice").await;
    alice.see("Merci @alice").await;
    bob.see("Merci @alice").await;

    carole.go("quitter le groupe");
    carole.see("Quitter ce groupe ?").await;
    carole.press("left enter");
    carole.not_see("Écrire à Vacances").await;
    alice.see("EN LIGNE 2/2").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn help_with_names_and_emojis() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let _bob = server.person("bob", "Bob l'éponge").await;
    write_to(&mut alice, "bob", "Bob l'éponge").await;
    alice.write("salut @");
    alice.see("Tab : compléter").await;
    alice.press("tab");
    alice.write(":coeu");
    alice.see("coeur").await;
    alice.press("enter enter");
    alice.see("salut @bob ❤️").await;
    // All of them can be looked through.
    alice.go("insérer un émoji");
    alice.write("fusée");
    alice.press("enter");
    alice.see("🚀").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn several_lines_and_links() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let _bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    alice.write("une");
    alice.press("alt+enter");
    alice.write("deux");
    alice.press("ctrl+j");
    alice.write("trois https://exemple.fr/a et http://exemple.fr/b");
    alice.press("enter");
    alice.calm().await;
    alice.see("trois https").await;
    alice.press("up o");
    alice.see("Ouvrir un lien").await;
    alice.press("2");
    let opened = Effect::Open("http://exemple.fr/b".into());
    assert!(alice.effects.contains(&opened), "{:?}", alice.effects);
    alice.press("c");
    let copied = |e: &Effect| matches!(e, Effect::Copy(t) if t.starts_with("une\ndeux\ntrois"));
    assert!(alice.effects.iter().any(copied), "{:?}", alice.effects);
}
