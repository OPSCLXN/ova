//! Servers: channels, invitations, roles, permissions, moderation.

use ova_proto::Permissions;

use crate::people::{Person, TestServer};
use crate::talk::say;

/// Create a server and return an invitation to it.
pub async fn found(p: &mut Person, name: &str) -> String {
    p.go("créer un serveur");
    p.see("Les copains").await;
    p.write(name);
    p.press("enter");
    p.see("Écrire dans general").await;
    invite(p).await
}

async fn invite(p: &mut Person) -> String {
    p.go("inviter quelqu'un");
    p.see("Créer l'invitation").await;
    p.press("tab tab enter");
    p.see("Le code à donner").await;
    let screen = p.screen();
    let code = screen
        .split_whitespace()
        .find(|w| w.len() == 19 && w.matches('-').count() == 3);
    let code = code.unwrap().to_string();
    p.press("esc");
    code
}

pub async fn join(p: &mut Person, code: &str) {
    p.go("rejoindre un serveur");
    p.see("Code d'invitation").await;
    p.write(&code.to_lowercase().replace('-', " "));
    p.press("enter");
    p.see("Écrire dans general").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_and_its_channels() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Chez nous").await;
    join(&mut bob, &code).await;
    bob.see("Chez nous").await;
    alice.see("EN LIGNE 2/2").await;

    alice.go("nouveau salon");
    alice.write("cuisine");
    alice.press("enter enter");
    alice.write("Les recettes");
    alice.press("enter");
    alice.see("Salon « cuisine » créé").await;
    bob.see("cuisine").await;
    bob.go("# cuisine");
    bob.see("cuisine — Les recettes").await;
    say(&mut bob, "Qui sait faire les crêpes ? @alice").await;
    // Alice is in the other channel.
    alice.see("Bob (#cuisine) : Qui sait").await;
    alice.see("@1").await;
    alice.press("alt+down");
    alice.see("les crêpes").await;
    alice.not_see("@1").await;
    // Round and round.
    alice.press("alt+up");
    alice.see("Écrire dans general").await;
    alice.press("alt+up");
    alice.see("Écrire dans cuisine").await;

    // Channels are renamed and moved from their menu.
    alice.press("shift+tab space");
    alice.see("Déplacer vers le haut").await;
    alice.press("h");
    bob.until("cuisine d'abord", |s| {
        s.find("# cuisine") < s.find("# general")
    })
    .await;
    alice.press("e");
    alice.see("Modifier le salon").await;
    alice.write("s");
    alice.press("enter enter");
    alice.see("Salon modifié").await;
    bob.see("cuisines — Les recettes").await;
    alice.press("x");
    alice.see("Supprimer ce salon ?").await;
    alice.press("left enter");
    // Bob was there: he is taken elsewhere.
    bob.see("Écrire dans general").await;
    bob.not_see("cuisines").await;

    // Fold the server: only what is new shows.
    alice.press("esc shift+tab left left");
    alice.see("▸ Chez nous").await;
    say(&mut bob, "ohé").await;
    alice.see(" 1 ").await;
    alice.press("right");
    alice.see("▾ Chez nous").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn roles_and_permissions() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Club").await;
    join(&mut bob, &code).await;
    alice.see("EN LIGNE 2/2").await;
    let screen = bob.screen();
    bob.go("> nouveau salon");
    bob.press("esc");
    assert!(!screen.contains("Nouveau salon"));

    // Nobody but moderators may write in this channel.
    alice.go("droits dans ce salon");
    alice.see("everyone").await;
    alice.write("everyone");
    alice.press("enter");
    alice.see("Écrire des messages : ‹ comme ailleurs ›").await;
    alice.press("down right right");
    alice.see("Écrire des messages : ‹ non ›").await;
    alice.press("tab tab tab tab tab tab tab tab tab");
    while !alice.screen().contains("Droits enregistrés") {
        alice.press("enter");
        alice.wait(30).await;
    }
    bob.see("Vous ne pouvez pas écrire ici").await;
    alice.see("−écrire des messages").await;
    alice.press("esc");

    // A role that gives the right to manage channels.
    alice.go("> rôles");
    alice.see("+ Nouveau rôle").await;
    alice.press("enter");
    alice.write("Équipe");
    alice.press("enter right right right right enter");
    alice.press("tab tab tab tab");
    alice.see("› [ ] Gérer les salons").await;
    alice.press("space");
    alice.see("[✓] Gérer les salons").await;
    while !alice.screen().contains("Rôle créé") {
        alice.press("enter");
        alice.wait(30).await;
    }
    alice.see("0 membre").await;
    alice.press("esc");
    alice.press("f3");
    alice.press("f3");
    // Give it to Bob, from the members column.
    alice.press("tab");
    if !alice.screen().contains("Entrée : actions") {
        alice.press("tab");
    }
    alice.see("Entrée : actions").await;
    alice.press("down enter");
    alice.see("Rôles").await;
    alice.press("r");
    alice.see("[ ] Équipe").await;
    alice.press("enter");
    alice.see("[✓] Équipe").await;
    bob.may(Permissions::MANAGE_CHANNELS).await;
    bob.go("nouveau salon");
    bob.see("Nouveau salon").await;
    bob.write("projets");
    bob.press("enter enter enter");
    bob.calm().await;
    alice.see("projets").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn moderation() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Forum").await;
    join(&mut bob, &code).await;
    say(&mut bob, "publicité !!!").await;
    alice.see("publicité").await;
    alice.press("up d left enter");
    bob.not_see("publicité").await;

    alice.go("> membres");
    alice.write("bob");
    alice.press("enter x");
    alice.see("Exclure cette personne ?").await;
    alice.press("left enter");
    alice.see("Bob a été exclu·e").await;
    bob.see("Vous avez été exclu·e de Forum").await;
    bob.not_see("Écrire dans general").await;
    alice.press("esc");
    alice.see("EN LIGNE 1/1").await;

    // An exclusion can be undone with an invitation; a ban cannot.
    let code = invite(&mut alice).await;
    join(&mut bob, &code).await;
    alice.see("EN LIGNE 2/2").await;
    alice.go("> membres");
    alice.write("bob");
    alice.press("enter b");
    alice.see("Bannir Bob ?").await;
    alice.write("trop de publicité");
    alice.press("enter");
    alice.see("Bob a été banni·e").await;
    bob.see("Vous avez été banni·e de Forum").await;
    alice.press("esc");
    bob.go("rejoindre un serveur");
    bob.write(&code);
    bob.press("enter");
    bob.see("banni").await;
    bob.press("esc");
    alice.go("personnes bannies");
    alice.see("trop de publicité").await;
    alice.press("enter left enter");
    alice.see("Personne n'est banni").await;
    alice.press("esc");
    join(&mut bob, &code).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn owners_and_nicknames() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    let code = found(&mut alice, "Asso").await;
    join(&mut bob, &code).await;
    bob.go("mon pseudo ici");
    bob.see("Pseudo sur Asso").await;
    bob.write("Trésorier");
    bob.press("enter");
    alice.see("Trésorier").await;

    alice.go("invitations en cours");
    alice.see("1 utilisation").await;
    alice.press("down enter x");
    alice.see("Invitation révoquée").await;
    alice.press("esc");

    alice.go("transmettre");
    alice.see("À qui transmettre Asso ?").await;
    alice.press("enter");
    alice.see("Transmettre le serveur ?").await;
    alice.press("left enter");
    let bobs = server.id("bob").await;
    bob.learns(|asso| asso.summary.owner == bobs).await;
    bob.go("supprimer le serveur");
    bob.see("Son nom, pour confirmer").await;
    bob.write("Asso !");
    bob.press("enter");
    bob.see("Ce n'est pas le nom").await;
    bob.press("backspace backspace enter");
    bob.not_see("▾ Asso").await;
    alice.see("Le serveur Asso a été supprimé").await;
    alice.not_see("▾ Asso").await;
}
