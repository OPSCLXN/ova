//! Files: joining, seeing, saving.

use std::time::Duration;

use ova_term::ImageTier;

use crate::people::{write_png, TestServer};
use crate::talk::write_to;

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_from_one_to_the_other() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    let folder = alice.dir.join("photos");
    std::fs::create_dir_all(folder.join("vacances")).unwrap();
    let photo = folder.join("vacances").join("plage.png");
    write_png(&photo, 640, 360);
    std::fs::write(folder.join("vacances").join("liste.txt"), "crème solaire").unwrap();

    alice.press("ctrl+o");
    alice.see("Joindre un fichier").await;
    alice.write(&folder.display().to_string());
    alice.press("enter");
    alice.see("vacances/").await;
    alice.press("enter");
    alice.see("plage.png").await;
    alice.write("plage");
    alice.press("enter");
    alice.see("plage.png").await;
    alice.see("prêt").await;
    // Added by mistake, then taken back.
    alice.press("ctrl+o");
    alice.see("liste.txt").await;
    alice.write("liste");
    alice.press("enter");
    alice.see("liste.txt · 14 octets · prêt").await;
    alice.press("ctrl+x");
    alice.see("liste.txt retiré").await;
    alice.write("Regarde");
    alice.press("enter");

    bob.see("Alice : Regarde").await;
    bob.press("ctrl+n");
    bob.see("plage.png").await;
    bob.until_pictures(1).await;
    bob.press("up");
    assert!(bob.marked().contains("plage.png"), "{}", bob.marked());
    bob.press("v");
    bob.see("640 × 360").await;
    bob.press("s");
    bob.see("plage.png enregistré").await;
    let saved = bob.files().downloads.join("plage.png");
    assert_eq!(
        std::fs::read(&saved).unwrap(),
        std::fs::read(&photo).unwrap()
    );
    bob.press("esc");
    bob.not_see("640 × 360").await;
    // Again: not over the first one.
    bob.press("s");
    bob.see("plage (2).png enregistré").await;

    // What was received is forgotten when logging out.
    let cache = bob.files().cache.join("images");
    assert!(std::fs::read_dir(&cache).unwrap().count() > 0);
    bob.press("esc");
    bob.go("se déconnecter");
    bob.press("left enter");
    bob.see("Connexion à").await;
    assert!(!cache.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn several_files_from_several_folders() {
    let mut server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    let folder = alice.dir.join("photos");
    for (place, name, w) in [
        ("mer", "a.png", 300),
        ("mer", "b.png", 200),
        ("ville", "c.png", 100),
    ] {
        std::fs::create_dir_all(folder.join(place)).unwrap();
        let file = folder.join(place).join(name);
        write_png(&file, w, 80);
        // The latest come first: the widest.
        let changed = std::time::SystemTime::now() - Duration::from_secs(u64::from(1000 - w));
        let file = std::fs::File::options().append(true).open(file).unwrap();
        file.set_modified(changed).unwrap();
    }
    alice.press("ctrl+o");
    alice.see("Joindre un fichier").await;
    alice.write(&folder.display().to_string());
    alice.press("enter");
    alice.see("ville/").await;
    // In and out of folders with the arrows, ticking files on the way.
    alice.press("home right");
    alice.see("b.png").await;
    alice.press("space");
    alice.see("(1 choisi)").await;
    alice.press("space");
    alice.see("(2 choisis)").await;
    // Once more on the last one: in fact, no; then yes.
    alice.press("space");
    alice.see("(1 choisi)").await;
    alice.press("space");
    alice.see("(2 choisis)").await;
    alice.see("✓ a.png").await;
    alice.see("✓ b.png").await;
    alice.see("Échap : annuler").await;
    alice.press("left");
    alice.see("ville/").await;
    alice.press("end enter");
    alice.see("c.png").await;
    alice.press("backspace");
    alice.see("mer/").await;
    alice.press("end right");
    // Found by its name, chosen from the list; Enter then only ends.
    alice.see("c.png").await;
    alice.write("c.p");
    alice.press("end up space");
    alice.see("(3 choisis)").await;
    alice.press("enter");
    alice.not_see("Joindre").await;
    alice
        .until("trois fichiers prêts", |s| s.matches("prêt").count() == 3)
        .await;

    // Changing one's mind takes back what was chosen this time only.
    alice.press("ctrl+o");
    alice.see("│    c.png").await;
    alice.press("space");
    alice.see("(1 choisi)").await;
    alice.press("esc");
    alice.not_see("Joindre").await;
    assert_eq!(alice.screen().matches("▤").count(), 3, "{}", alice.screen());
    alice.press("enter");
    alice.calm().await;
    bob.see("Alice : 3 fichiers").await;
    bob.press("ctrl+n");
    bob.until_pictures(3).await;

    // From one picture to the next, both ways, without going past either end.
    bob.press("up v");
    bob.see("300 × 80").await;
    for (key, shown) in [
        ("left", "300 × 80"),
        ("right", "200 × 80"),
        ("n", "100 × 80"),
        ("right", "100 × 80"),
        ("p", "200 × 80"),
    ] {
        bob.press(key);
        bob.see(shown).await;
    }
    // Without the server, what was already seen still is.
    server.stop().await;
    bob.press("esc");
    bob.see("Hors ligne").await;
    bob.press("v");
    bob.see("300 × 80").await;
    bob.press("esc s");
    bob.see("Hors ligne : impossible").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_sent_is_explained() {
    let server = TestServer::with(ova_server::Settings {
        require_email: false,
        max_attachment_bytes: 1000,
        ..ova_server::Settings::default()
    });
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    let big = alice.dir.join("gros.bin");
    std::fs::write(&big, vec![7; 2000]).unwrap();
    alice.paste(&big.display().to_string());
    alice.press("j");
    alice.see("pas plus de").await;
    let small = alice.dir.join("petit.bin");
    std::fs::write(&small, vec![7; 900]).unwrap();
    alice.paste(&format!("'{}'", small.display()));
    alice.see("Coller son chemin").await;
    alice.press("j");
    // Sent at once, with no text: it leaves as soon as the file is there.
    alice.press("enter");
    alice.see("partira dès que").await;
    alice.not_see("prêt").await;
    alice.not_see("envoi 0").await;
    alice.calm().await;
    bob.see("Alice : petit.bin").await;
    // A path can be pasted as a text too.
    alice.paste(&small.display().to_string());
    alice.press("c");
    alice.see("petit.bin").await;
    let start: String = small.display().to_string().chars().take(8).collect();
    let written = alice.screen().contains(&format!("› {start}"));
    assert!(written, "{}", alice.screen());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_pictures_files_can_still_be_saved() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    bob.tier(ImageTier::None);
    // Why is told where keys are.
    bob.press("f1 end");
    bob.see("non : elles s'enregistrent comme des fichiers")
        .await;
    bob.press("esc");
    write_to(&mut alice, "bob", "Bob").await;
    let photo = alice.dir.join("photo.png");
    write_png(&photo, 64, 64);
    alice.paste(&photo.display().to_string());
    alice.press("j");
    alice.see("prêt").await;
    alice.press("enter");
    bob.see("Alice : photo.png").await;
    bob.press("ctrl+n");
    bob.see("photo.png · ").await;
    bob.wait(100).await;
    assert_eq!(bob.pictures(), 0);
    bob.press("up v");
    bob.see("ne montre pas d'images").await;
    bob.press("s");
    bob.see("photo.png enregistré").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_not_what_it_says() {
    let server = TestServer::start();
    let mut alice = server.person("alice", "Alice").await;
    let mut bob = server.person("bob", "Bob").await;
    write_to(&mut alice, "bob", "Bob").await;
    let fake = alice.dir.join("photo.png");
    std::fs::write(&fake, b"\x89PNG\r\n\x1a\nmais en fait non").unwrap();
    alice.paste(&fake.display().to_string());
    alice.press("j");
    alice.see("prêt").await;
    alice.press("enter");
    bob.see("Alice : photo.png").await;
    bob.press("ctrl+n");
    bob.see("photo.png · ").await;
    bob.wait(200).await;
    assert_eq!(bob.pictures(), 0);
    bob.press("up v");
    bob.see("Image abîmée").await;
    bob.press("esc");
}
