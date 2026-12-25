//! What hands do without thinking, wherever the keyboard is: the usual keys,
//! pasting, changing one's mind.

use ova_client::app::Effect;
use ova_proto::MessageTarget;
use ova_server::db::NewMessage;
use ova_term::Size;

use crate::people::{Person, TestServer};
use crate::servers::{found, join};
use crate::talk::{say, write_to};

#[tokio::test(flavor = "multi_thread")]
async fn someone_new_is_never_lost() {
    let server = TestServer::start();
    let _bob = server.person("bob", "Bob").await;
    let mut p = server.person("alice", "Alice").await;
    // There is only the column of conversations: whatever the keys, the
    // keyboard stays there.
    for keys in [
        "tab",
        "shift+tab",
        "esc",
        "i",
        "left",
        "right",
        "f2",
        "f3",
        "ctrl+z",
        "ctrl+q",
        "ctrl+s",
        "ctrl+d",
    ] {
        p.press(keys);
        p.see("Bienvenue, Alice").await;
        p.see("MESSAGES").await;
        p.press("home down space");
        p.until(&format!("un menu après {keys}"), |s| {
            s.contains("Créer un")
        })
        .await;
        p.press("esc");
    }
    p.paste("quelque chose");
    p.press("home space");
    p.see("Écrire à quelqu'un").await;
    p.press("esc");
    // The same in a window with room for only one part at a time.
    p.resize(50, 16);
    p.press("tab home down space");
    p.see("Créer un serveur").await;
    p.press("esc");
    // Once somewhere, the column may be hidden.
    p.resize(100, 30);
    write_to(&mut p, "bob", "Bob").await;
    p.press("f2");
    p.not_see("MESSAGES").await;
    p.write("là");
    p.see("› là").await;
    p.press("f2");
    p.see("MESSAGES").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_part_of_the_screen_has_its_key() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Les copains").await;
    join(&mut bob, &code).await;
    say(&mut alice, "bonjour").await;
    alice.see("EN LIGNE 2/2").await;

    // From any of them to any other, in a large window and where only one fits.
    let parts = [
        ("ctrl+z", "bonjour"),
        ("ctrl+q", "general"),
        ("ctrl+d", "Alice"),
        ("ctrl+s", ""),
    ];
    for (w, h) in [(110, 32), (50, 16)] {
        alice.resize(w, h);
        for (from, _) in parts {
            for (to, there) in parts {
                alice.press(from);
                alice.press(to);
                let marked = alice.marked();
                let writing = there.is_empty();
                let right = marked.contains(there) && marked.is_empty() == writing;
                assert!(right, "{from} {to} : {marked}\n{}", alice.screen());
                assert_eq!(alice.is_writing(), writing, "{from} {to}");
            }
        }
    }

    // What is hidden shows for as long as the keyboard is there.
    alice.resize(110, 32);
    alice.press("f2 f3");
    let screen = alice.screen();
    assert!(!screen.contains("MESSAGES") && !screen.contains("EN LIGNE"));
    alice.press("ctrl+q");
    alice.see("MESSAGES").await;
    alice.press("ctrl+d");
    alice.see("EN LIGNE").await;
    assert!(!alice.screen().contains("MESSAGES"));
    alice.press("ctrl+q enter");
    assert!(!alice.screen().contains("MESSAGES"));
    assert!(alice.is_writing());

    // Where there is nobody to list, the keyboard stays where it was.
    write_to(&mut alice, "bob", "Bob").await;
    alice.press("ctrl+d ctrl+z");
    assert!(alice.is_writing(), "nothing was said yet either");
    // Undoing keeps a key of its own.
    alice.write("un deux");
    alice.press("alt+z");
    alice.see("› un").await;
    assert!(!alice.screen().contains("un deux"));
    alice.press("alt+y");
    alice.see("› un deux").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_matters_is_on_the_screen() {
    let mut server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let _bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    alice.wait(5200).await; // the welcome words are gone
    assert!(alice.line(-1).contains("› "), "{}", alice.line(-1));
    assert!(alice.line(0).contains("Bob — en ligne"));
    let screen = alice.screen();
    for what in ["F1", "Tab", "Ctrl", "kitty", "vidéo"] {
        assert!(!screen.contains(what), "{what}\n{screen}");
    }

    // But a server that does not answer is, wherever the keyboard is.
    server.stop().await;
    alice.see("Hors ligne").await;
    let places = ["ctrl+s", "ctrl+q", "f1", "esc ctrl+k"];
    for (w, h) in [(110, 32), (50, 16)] {
        alice.resize(w, h);
        for keys in places {
            alice.press(keys);
            let first = alice.line(0);
            let told = first.contains("Hors ligne") || first.contains("Connexion…");
            assert!(told, "{w} {keys} : {first}");
        }
        alice.press("esc ctrl+s");
    }
    server.resume();
    alice.not_see("Hors ligne").await;
    alice.not_see("Connexion…").await;
    assert!(alice.line(0).contains("Bob"), "{}", alice.line(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_is_sensible_everywhere() {
    let server = TestServer::start();
    let _bob = server.person("bob", "Bob").await;
    let mut p = server.person("alice", "Alice").await;
    write_to(&mut p, "bob", "Bob").await;
    p.write("en fait non");
    p.press("ctrl+c");
    p.not_see("en fait non").await;
    assert!(!p.screen().contains("Pour quitter"));
    p.press("ctrl+c");
    p.see("Pour quitter : Ctrl+A").await;
    p.press("f1");
    p.see("En écrivant").await;
    p.press("ctrl+c");
    p.not_see("En écrivant").await;
    p.go("réglages");
    p.see("Réglages").await;
    p.press("ctrl+c");
    p.not_see("Tab : suivant").await;
    assert!(!p.effects.contains(&Effect::Quit));

    // Where to log in, it leads back to the servers.
    p.go("se déconnecter");
    p.see("Se déconnecter ?").await;
    p.press("left enter");
    p.see("Connexion à Ova").await;
    p.press("ctrl+c");
    p.see("Où se connecter ?").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pasting_wherever_the_keyboard_is() {
    let server = TestServer::start();
    let mut bob = server.person("bob", "Bob").await;
    let mut p = server.person("alice", "Alice").await;
    p.go("écrire à quelqu'un");
    p.see("Son identifiant").await;
    p.paste("bob\n");
    p.press("enter");
    p.see("Écrire à Bob").await;
    // From the messages or a column, it goes to the message.
    say(&mut p, "une ligne").await;
    p.press("up");
    p.paste("deux\nlignes");
    p.see("lignes").await;
    p.press("enter");
    p.calm().await;
    bob.unread(2).await;
    bob.press("ctrl+n");
    bob.see("Écrire à Alice").await;
    bob.see("deux").await;
    bob.see("lignes").await;
    // In a list, it is looked for.
    p.press("ctrl+k");
    p.paste("  insérer un émoji ");
    p.press("enter");
    p.paste("fusée");
    p.press("enter");
    p.see("🚀").await;
    p.press("ctrl+c");

    // A file dropped on the window: its path is pasted by the terminal.
    let file = p.dir.join("photo.png");
    crate::people::write_png(&file, 40, 30);
    p.paste(&format!("'{}'", file.display()));
    p.see("Joindre ce fichier").await;
    p.press("c");
    p.see("photo.png").await;
    p.press("ctrl+c");
    p.not_see("photo.png").await;
    p.paste(&file.display().to_string());
    p.press("j enter");
    p.until_pictures(1).await;
    bob.until_pictures(1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_not_sent_can_be_given_up() {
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
    for text in ["à garder", "à oublier"] {
        alice.write(text);
        alice.press("enter");
    }
    alice.see("il partira au retour").await;
    alice.press("up space");
    alice.see("Abandonner").await;
    alice.press("c");
    let copied = Effect::Copy("à oublier".into());
    assert!(alice.effects.contains(&copied), "{:?}", alice.effects);
    alice.press("esc up d");
    alice.not_see("à oublier").await;
    // Trying again before the connection is back changes nothing.
    alice.press("up r");
    alice.see("il partira au retour").await;
    server.resume();
    alice.not_see("il partira au retour").await;
    bob.see("à garder").await;
    bob.wait(200).await;
    let screen = bob.screen();
    assert!(!screen.contains("à oublier"), "{screen}");
    assert_eq!(screen.matches("à garder").count(), 1, "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn trying_again_without_waiting() {
    let mut server = TestServer::start();
    let p = server.person("alice", "Alice").await;
    server.stop().await;
    let mut p = p.restart().await;
    p.app.start(None);
    p.see("Nouvel essai dans").await;
    p.see("Entrée : réessayer").await;
    server.resume();
    p.press("enter");
    p.see("Bienvenue, Alice").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn going_elsewhere_without_waiting() {
    let mut server = TestServer::start();
    let p = server.person("alice", "Alice").await;
    server.stop().await;
    let mut p = p.restart().await;
    p.app.start(None);
    p.see("Nouvel essai dans").await;
    p.press("f1");
    p.see("En écrivant").await;
    p.press("esc");
    p.see("Nouvel essai dans").await;
    p.press("esc");
    p.see("Où se connecter ?").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_where_nobody_answers() {
    let mut p = Person::new(Size::new(100, 30));
    p.app.start(None);
    p.press("down enter");
    p.see("Adresse").await;
    // Reserved: this name leads nowhere, anywhere.
    p.write("serveur.invalid");
    p.press("enter");
    p.see("serveur.invalid:24454 : ").await;
    p.see("introuvable").await;
    // It is still there to be corrected.
    p.press("esc");
    p.see("Où se connecter ?").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn from_an_answer_to_what_it_answers() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    say(&mut alice, "Qui a la clé ?").await;
    say(&mut alice, "Celle du local.").await;
    bob.unread(2).await;
    bob.press("ctrl+n");
    bob.see("Écrire à Alice").await;
    bob.see("Celle du local.").await;
    bob.press("up up r");
    bob.see("Réponse à Alice").await;
    let from = server.id("alice").await;
    let dm = server.db.open_dm_1to1(from, server.id("bob").await).await;
    let target = MessageTarget::Dm(dm.unwrap());
    let (so_far, _, _) = server.db.history(target, None, 10).await.unwrap();
    let question = so_far.iter().map(|m| m.id).min().unwrap();
    for i in 1..=230 {
        let msg = NewMessage {
            target,
            author: from,
            body: format!("autre chose {i}."),
            reply_to: None,
            attachments: Vec::new(),
            mentions: Vec::new(),
        };
        let at = 1_760_000_000_000 + i * 60_000;
        server.db.insert_message(msg, at).await.unwrap();
    }
    say(&mut bob, "Moi !").await;
    alice.see("Moi !").await;

    // What it answers is far above, and not there any more after coming back.
    let mut bob = bob.restart().await;
    bob.app.start(None);
    bob.see("Moi !").await;
    bob.see("↪ un message plus ancien").await;
    bob.press("up g");
    bob.see("Qui a la clé ?").await;
    bob.see("Celle du local.").await;
    bob.see("autre chose 1.").await;
    bob.not_see("↪").await;
    // It is chosen: its menu is the one that opens.
    bob.press("c");
    let copied = Effect::Copy("Qui a la clé ?".into());
    assert!(bob.effects.contains(&copied), "{:?}", bob.effects);
    bob.press("esc esc");
    bob.see("Moi !").await;
    bob.see("↪ Alice : Qui a la clé ?").await;

    // Another key meanwhile, and one stays where one is.
    let mut bob = bob.restart().await;
    bob.app.start(None);
    bob.see("↪ un message plus ancien").await;
    bob.press("up g esc");
    bob.wait(300).await;
    assert!(bob.screen().contains("Moi !"), "{}", bob.screen());

    // Deleted meanwhile, there is nowhere to go.
    server.db.delete_message(question).await.unwrap();
    bob.press("up g");
    bob.see("Ce message a été supprimé").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_help_is_read_in_a_small_window() {
    let server = TestServer::start();
    let mut p = server.person("alice", "Alice").await;
    p.resize(70, 18);
    p.press("f1");
    p.see("Partout").await;
    p.see("↑ ↓ : défiler").await;
    p.press("pagedown pagedown");
    p.not_see("Partout").await;
    p.press("end end pagedown down space");
    p.see("citation").await;
    p.press("pageup up");
    p.not_see("citation").await;
    p.press("home");
    p.see("Partout").await;
    p.press("esc");
    p.not_see("Partout").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_goes_with_the_channel_or_to_another_device() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Club").await;
    join(&mut bob, &code).await;
    alice.go("nouveau salon");
    alice.write("vocal");
    alice.press("enter right enter enter");
    alice.see("Salon « vocal » créé").await;
    bob.see("vocal").await;
    for (p, people) in [(&mut alice, 1), (&mut bob, 2)] {
        p.see("♪ vocal").await;
        p.go("♪ vocal");
        p.see("Écrire dans vocal").await;
        p.press("f8");
        p.see(&format!("{people} en appel")).await;
        p.calm().await;
    }
    // What is said there with the keyboard too.
    say(&mut alice, "le lien : https://exemple.fr").await;
    bob.see("le lien : https://exemple.fr").await;
    // Bob goes on from another device.
    let mut phone = Person::new(Size::new(100, 30));
    phone.app.start(Some(server.link()));
    phone.see("Adresse e-mail").await;
    phone.write("bob@exemple.fr");
    phone.press("enter");
    phone.write(crate::people::PASSWORD);
    phone.press("enter");
    phone.see("♪ vocal").await;
    phone.go("♪ vocal");
    phone.see("Écrire dans vocal").await;
    phone.see("le lien : https://exemple.fr").await;
    phone.press("f8");
    bob.see("L'appel continue sur un autre de vos appareils")
        .await;

    // The channel is deleted: nobody is in a call any more.
    alice.go("supprimer le salon");
    alice.see("Supprimer ce salon ?").await;
    alice.press("left enter");
    phone.see("Écrire dans general").await;
    phone.press("f4");
    phone.see("Vous n'êtes dans aucun appel").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_keyboard_is_never_on_nothing() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    // Nothing was said yet: there is nothing above to go to.
    alice.press("up tab");
    alice.press("esc");
    alice.press("up up");
    alice.write("premier");
    alice.press("enter");
    alice.calm().await;
    say(&mut alice, "deuxième").await;
    say(&mut alice, "troisième").await;
    bob.unread(3).await;
    bob.press("ctrl+n");
    bob.see("Écrire à Alice").await;
    bob.see("troisième").await;
    // The message chosen is taken away: its neighbour is chosen instead.
    bob.press("up up");
    alice.press("up up d left enter");
    bob.not_see("deuxième").await;
    assert!(bob.marked().contains("troisième"), "{}", bob.marked());
    bob.press("c");
    let copied = Effect::Copy("troisième".into());
    assert!(bob.effects.contains(&copied), "{:?}", bob.effects);
    // And once there is none left, the keyboard is back to writing.
    alice.press("esc up d left enter");
    alice.not_see("troisième").await;
    alice.press("esc up d left enter");
    bob.not_see("premier").await;
    bob.write("tout a disparu ?");
    bob.see("› tout a disparu ?").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn excluded_during_a_call() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Club").await;
    join(&mut bob, &code).await;
    alice.go("nouveau salon");
    alice.write("vocal");
    alice.press("enter right enter enter");
    alice.see("Salon « vocal » créé").await;
    bob.see("♪ vocal").await;
    bob.go("♪ vocal");
    bob.see("Écrire dans vocal").await;
    bob.press("f8");
    bob.see("1 en appel").await;
    alice.go("> membres");
    alice.write("bob");
    alice.press("enter x");
    alice.see("Exclure cette personne ?").await;
    alice.press("left enter");
    bob.see("Vous avez été exclu·e de Club").await;
    bob.not_see("en appel").await;
    // Nowhere to write any more: the keyboard is in the column.
    bob.press("home down space");
    bob.see("Créer un serveur").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bell_for_whoever_looks_elsewhere() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let bob = server.person("bob", "Bob").await;
    let settings = bob.files().config;
    let mut text = std::fs::read_to_string(&settings).unwrap_or_default();
    text.push_str("\nnotifications = \"cloche\"\n");
    std::fs::write(&settings, text).unwrap();
    let mut bob = bob.restart().await;
    bob.app.start(None);
    bob.see("Bienvenue, Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    bob.look(false);
    say(&mut alice, "tu es là ?").await;
    bob.unread(1).await;
    assert!(bob.effects.contains(&Effect::Bell), "{:?}", bob.effects);
}
