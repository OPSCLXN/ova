//! The screens of the documentation, made by using the application.
//!
//! `OVA_SHOTS=folder cargo test -p ova-client --test ui gallery -- --ignored`

use ova_term::Size;

use crate::people::{write_png, Person, TestServer};
use crate::servers::{found, join};
use crate::talk::{say, write_to};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "makes the pictures of the documentation"]
async fn gallery() {
    let server = TestServer::start();
    let mut new = Person::new(Size::new(100, 30));
    new.app.start(None);
    new.shot("debut");
    let mut alice = server.person("alice", "Alice Martin").await;
    let mut bob = server.person("bob", "Bob").await;
    let mut carole = server.person("carole", "Carole").await;
    alice.wait(5200).await; // the welcome words are gone
    write_to(&mut alice, "bob", "Bob").await;
    alice.write("Salut Bob, **ça va** ? :coeur");
    alice.press("tab enter");
    alice.calm().await;
    bob.see("ça va").await;
    let code = found(&mut alice, "Les copains").await;
    join(&mut bob, &code).await;
    join(&mut carole, &code).await;
    alice.go("nouveau salon");
    alice.write("photos");
    alice.press("enter enter");
    alice.write("Vos plus belles images");
    alice.press("enter");
    alice.calm().await;
    say(&mut alice, "Bienvenue à tous les deux !").await;
    say(&mut bob, "Merci *Alice* :) voilà le code :").await;
    bob.paste("```\nfn main() {\n    println!(\"bonjour\");\n}\n```");
    bob.press("enter");
    bob.calm().await;
    say(
        &mut carole,
        "@alice tu as vu la photo d'hier ? `ova` marche bien !",
    )
    .await;
    let photo = alice.dir.join("photo.png");
    write_png(&photo, 320, 180);
    alice.paste(&photo.display().to_string());
    alice.shot("coller-un-fichier");
    alice.press("j");
    alice.see("prêt").await;
    alice.write("Oui, la voilà");
    alice.shot("joindre");
    alice.press("enter");
    alice.calm().await;
    bob.see("Oui, la voilà").await;
    bob.until_pictures(1).await;
    bob.wait(5200).await;
    bob.press("up");
    bob.shot("salon");
    bob.press("space");
    bob.shot("menu-message");
    bob.press("v");
    bob.see("320 × 180").await;
    bob.shot("image");
    bob.press("esc");
    crate::playing::shots(&mut alice, &mut bob).await;
    bob.press("ctrl+k");
    bob.shot("palette");
    bob.press("esc f1");
    bob.shot("aide");
    bob.press("esc");
    bob.go("réglages");
    bob.shot("reglages");
    bob.press("esc");
    bob.resize(80, 24);
    bob.shot("80x24");
    bob.resize(50, 20);
    bob.shot("etroit");
}
