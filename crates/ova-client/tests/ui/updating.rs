//! A new version of Ova comes out.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use minisign::{KeyAlgorithm, KeyPair};
#[cfg(unix)]
use ova_client::app::Effect;
use ova_client::app::Renewal;
use ova_client::{Config, State};
use ova_net::update::{file_name, Release, Updates, Version, SIGNATURE, SUMS};
use ova_term::Size;

use crate::people::{temporary, Person, TestServer};
use crate::servers::found;

/// Where versions are published, and an Ova installed that looks there.
struct Publisher {
    keys: KeyPair,
    at: PathBuf,
}

impl Drop for Publisher {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.at);
    }
}

/// What the program is before any update.
const FIRST: &str = "la version installée";

impl Publisher {
    fn new() -> Self {
        Self {
            keys: KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap(),
            at: temporary("publie"),
        }
    }

    /// Publish a program that only says its version.
    fn publish(&self, version: Version) {
        self.publish_as(version, file_name("ova"));
    }

    fn publish_as(&self, version: Version, name: String) {
        let program = format!("#!/bin/sh\necho ova {version}\n");
        let sum = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, program.as_bytes());
        std::fs::write(self.at.join(&name), program).unwrap();
        let list = Release::list(version, &[(name, sum.as_ref().try_into().unwrap())]);
        let signature = minisign::sign(None, &self.keys.sk, list.as_bytes(), None, None);
        std::fs::write(self.at.join(SIGNATURE), signature.unwrap().into_string()).unwrap();
        std::fs::write(self.at.join(SUMS), list).unwrap();
    }

    /// Nothing is there any more.
    fn withdraw(&self) {
        std::fs::remove_file(self.at.join(SUMS)).unwrap();
    }

    /// The program in this folder, which looks here.
    fn renewal(&self, folder: &Path) -> Renewal {
        let program = folder.join("ova");
        std::fs::write(&program, FIRST).unwrap();
        #[cfg(unix)]
        {
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(&program, mode).unwrap();
        }
        let key = minisign_verify::PublicKey::from_base64(&self.keys.pk.to_base64()).unwrap();
        Renewal {
            updates: Arc::new(Updates::new(self.at.to_str().unwrap(), vec![key])),
            program,
        }
    }

    /// Someone who has a server to write in, and whose Ova looks here from now on.
    async fn person(&self, server: &TestServer) -> Person {
        let mut p = server.person("alice", "Alice").await;
        p.resize(110, 32);
        found(&mut p, "Club").await;
        self.reopen(p).await
    }

    /// Close Ova, and open it again.
    async fn reopen(&self, p: Person) -> Person {
        let renewal = self.renewal(&p.dir);
        let mut p = p.restart_with(renewal).await;
        p.app.start(None);
        p
    }
}

/// Keep pressing a key that does nothing, as someone busy would, until this shows.
async fn busy_until(p: &mut Person, text: &str) {
    let mut presses = 0;
    while !p.screen().contains(text) {
        presses += 1;
        assert!(presses < 2000, "{}", p.screen());
        p.press("left");
        p.wait(20).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn proposed_each_time_ova_opens() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version::current());
    let mut p = publisher.person(&server).await;
    p.see("Écrire dans general").await;
    p.wait(300).await;
    assert!(!p.screen().contains("vers la version"), "{}", p.screen());

    // One comes out just after: the next time is soon enough, however soon that is.
    publisher.publish(Version(999, 1, 0));
    let mut p = publisher.reopen(p).await;
    p.see("Mettre Ova à jour vers la version 999.1.0 ?").await;
    // What was on its way arrives behind it.
    p.see("Club").await;
    p.calm().await;
    let screen = p.screen();
    assert!(screen.contains("la version 999.1.0 ?"), "{screen}");
    assert!(screen.contains("Plus tard"), "{screen}");

    // Not now: no more of it until the next time.
    p.press("esc");
    p.not_see("vers la version").await;
    p.wait(2300).await;
    assert!(!p.screen().contains("999"), "{}", p.screen());
    let mut p = publisher.reopen(p).await;
    p.see("la version 999.1.0 ?").await;
    p.press("tab enter");
    p.not_see("vers la version").await;
    let program = std::fs::read_to_string(p.dir.join("ova")).unwrap();
    assert_eq!(program, FIRST);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn installed_from_the_keyboard() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version(999, 1, 0));
    let mut p = publisher.person(&server).await;
    let program = p.dir.join("ova");
    let installed = || std::fs::read_to_string(&program).unwrap();
    p.see("la version 999.1.0 ?").await;
    p.see("Club").await;
    p.calm().await;
    p.press("esc");
    p.not_see("vers la version").await;

    // Something newer still comes out before the user asks for it.
    publisher.publish(Version(999, 1, 1));
    p.go("mettre à jour");
    p.see("la version 999.1.1 ?").await;
    assert_eq!(installed(), FIRST);
    p.press("enter");
    // What to do next is asked at once: the last key was a yes.
    p.see("Redémarrer maintenant ?").await;
    assert!(installed().contains("echo ova 999.1.1"));
    p.press("enter");
    p.calm().await;
    assert_eq!(p.effects.last(), Some(&Effect::Restart(program.clone())));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_came_by_itself_is_not_in_the_way() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version(999, 3, 0));
    let mut p = publisher.person(&server).await;
    p.see("la version 999.3.0 ?").await;
    p.see("Club").await;
    p.calm().await;
    // Whoever writes loses nothing, and sending is not saying yes.
    p.write("salut");
    let screen = p.screen();
    assert!(!screen.contains("vers la version"), "{screen}");
    assert!(screen.contains("salut"), "{screen}");
    assert!(
        screen.contains("Ova 999.3.0 est disponible · Ctrl+K puis « mettre"),
        "{screen}"
    );
    p.press("enter");
    p.calm().await;
    p.see("Alice").await;
    let program = std::fs::read_to_string(p.dir.join("ova")).unwrap();
    assert_eq!(program, FIRST);

    // So for whoever goes elsewhere, or pastes.
    let mut p = publisher.reopen(p).await;
    p.see("la version 999.3.0 ?").await;
    p.see("Club").await;
    p.calm().await;
    p.press("ctrl+k");
    let screen = p.screen();
    assert!(!screen.contains("vers la version"), "{screen}");
    assert!(screen.contains("Écrire à quelqu'un"), "{screen}");
    let mut p = publisher.reopen(p).await;
    p.see("la version 999.3.0 ?").await;
    p.see("Club").await;
    p.calm().await;
    p.paste("collé");
    let screen = p.screen();
    assert!(!screen.contains("vers la version"), "{screen}");
    assert!(screen.contains("collé"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_busy_is_only_told() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version(999, 4, 0));
    let p = publisher.person(&server).await;
    let mut p = publisher.reopen(p).await;
    p.press("left");
    busy_until(&mut p, "Ova 999.4.0 est disponible").await;
    assert!(!p.screen().contains("vers la version"), "{}", p.screen());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_message_begun_meanwhile_is_not_lost() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version(999, 5, 0));
    let mut p = publisher.person(&server).await;
    p.see("la version 999.5.0 ?").await;
    p.see("Club").await;
    p.calm().await;
    p.press("enter");
    // They go on writing while it is received.
    p.write("je disais donc");
    p.see("Ova 999.5.0 est installé : il servira").await;
    let screen = p.screen();
    assert!(!screen.contains("Redémarrer"), "{screen}");
    assert!(screen.contains("je disais donc"), "{screen}");

    // When they want to, knowing what they would lose.
    p.press("ctrl+k");
    p.write("mettre à jour");
    p.see("redémarrer pour avoir la 999.5.0").await;
    p.press("enter");
    p.see("Un message que vous écriviez").await;
    p.press("enter");
    let program = p.dir.join("ova");
    assert_eq!(p.effects.last(), Some(&Effect::Restart(program)));
}

#[tokio::test(flavor = "multi_thread")]
async fn proposed_before_one_is_signed_in() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version(999, 6, 0));
    let home = temporary("client");
    let renewal = publisher.renewal(&home);
    let mut p = Person::with(Size::new(110, 32), home, Some(renewal));
    p.app.start(Some(server.link()));
    p.see("la version 999.6.0 ?").await;
    // What there is to fill in comes under it, and takes what is typed.
    p.see("Connexion à").await;
    assert!(
        p.screen().contains("la version 999.6.0 ?"),
        "{}",
        p.screen()
    );
    p.write("alice@exemple.fr");
    let screen = p.screen();
    assert!(!screen.contains("vers la version"), "{screen}");
    assert!(screen.contains("alice@exemple.fr"), "{screen}");
    // The palette is not there yet: something else is.
    assert!(screen.contains("« ova maj » l'installe"), "{screen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_comes_meanwhile_waits_under_it() {
    let publisher = Publisher::new();
    publisher.publish(Version(999, 9, 0));
    let home = temporary("client");
    let renewal = publisher.renewal(&home);
    let mut p = Person::with(Size::new(110, 32), home, Some(renewal));
    // Reserved: this name leads nowhere, anywhere.
    p.app.start(Some("serveur.invalid".parse().unwrap()));
    p.see("la version 999.9.0 ?").await;
    p.see("Autre serveur").await;
    let screen = p.screen();
    assert!(screen.contains("la version 999.9.0 ?"), "{screen}");
    p.press("esc");
    // What went wrong is said where it can be corrected.
    p.see("serveur.invalid:24454 : ").await;
    assert!(!p.screen().contains("999"), "{}", p.screen());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn where_only_an_administrator_writes() {
    use ova_net::update::replaceable;
    use std::os::unix::fs::PermissionsExt;
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version(999, 7, 0));
    let p = server.person("alice", "Alice").await;
    let system = p.dir.join("systeme");
    std::fs::create_dir(&system).unwrap();
    let renewal = publisher.renewal(&system);
    let allow = |mode| std::fs::set_permissions(&system, PermissionsExt::from_mode(mode)).unwrap();
    allow(0o555);
    if replaceable(&renewal.program) {
        return; // the administrator runs this test
    }
    let mut p = p.restart_with(renewal).await;
    p.resize(110, 32);
    p.app.start(None);
    // Saying yes would not help: what would is said instead.
    p.see("Ova 999.7.0 est disponible · « sudo ova maj »").await;
    assert!(!p.screen().contains("vers la version"), "{}", p.screen());
    allow(0o755);
}

#[tokio::test(flavor = "multi_thread")]
async fn not_made_for_this_computer() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish_as(Version(999, 8, 0), "ova-autre-machine".into());
    let mut p = publisher.person(&server).await;
    p.see("Écrire dans general").await;
    p.wait(300).await;
    assert!(!p.screen().contains("999"), "{}", p.screen());
    p.go("mettre à jour");
    p.see("n'est pas publiée pour ce type d'ordinateur").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_new() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version::current());
    let mut p = publisher.person(&server).await;
    p.see("Écrire dans general").await;
    p.go("mettre à jour");
    p.see("Vous avez la dernière version").await;

    // Someone else publishes there, or nobody does any more.
    let list = "# Ova 999.0.0\n";
    std::fs::write(publisher.at.join(SUMS), list).unwrap();
    p.go("mettre à jour");
    p.see("n'est pas signée par les auteurs d'Ova").await;
    publisher.withdraw();
    p.go("mettre à jour");
    p.see("Aucune version n'est publiée").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn looking_only_when_wanted() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version(999, 2, 0));
    // Someone who does not want Ova to look.
    let p = server.person("alice", "Alice").await;
    let config = Config {
        updates: false,
        ..Config::default()
    };
    config.save(&p.files().config).unwrap();
    let mut p = publisher.reopen(p).await;
    p.see("Bienvenue").await;
    p.wait(2300).await;
    assert!(!p.screen().contains("999"));
    assert_eq!(State::load(&p.files().state).unwrap().newer, None);
    // They still can, themselves.
    p.go("mettre à jour");
    p.see("la version 999.2.0 ?").await;
    p.press("esc");

    // It is remembered the next time, without looking again.
    publisher.withdraw();
    let mut p = publisher.reopen(p).await;
    p.see("Bienvenue").await;
    p.press("ctrl+k");
    p.write("mettre à jour");
    p.see("la version 999.2.0 est disponible").await;
}
