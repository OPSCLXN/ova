//! A new version of Ova comes out.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use minisign::{KeyAlgorithm, KeyPair};
#[cfg(unix)]
use ova_client::app::Effect;
use ova_client::app::Renewal;
use ova_client::{Config, State};
use ova_net::update::{file_name, Release, Updates, Version, SIGNATURE, SUMS};
use ova_term::Size;

use crate::people::{temporary, Person, TestServer};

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

impl Publisher {
    fn new() -> Self {
        Self {
            keys: KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap(),
            at: temporary("publie"),
        }
    }

    /// Publish a program that only says its version.
    fn publish(&self, version: Version) {
        let program = format!("#!/bin/sh\necho ova {version}\n");
        let name = file_name("ova");
        let sum = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, program.as_bytes());
        std::fs::write(self.at.join(&name), program).unwrap();
        let list = Release::list(version, &[(name, sum.as_ref().try_into().unwrap())]);
        let signature = minisign::sign(None, &self.keys.sk, list.as_bytes(), None, None);
        std::fs::write(self.at.join(SIGNATURE), signature.unwrap().into_string()).unwrap();
        std::fs::write(self.at.join(SUMS), list).unwrap();
    }

    fn renewal(&self, home: &Path) -> Renewal {
        let program = home.join("ova");
        std::fs::write(&program, "la version installée").unwrap();
        #[cfg(unix)]
        {
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
            std::fs::set_permissions(&program, mode).unwrap();
        }
        let key = minisign_verify::PublicKey::from_base64(&self.keys.pk.to_base64()).unwrap();
        Renewal {
            updates: Arc::new(Updates::new(self.at.to_str().unwrap(), vec![key])),
            program,
            after: Duration::ZERO,
        }
    }

    /// Someone whose Ova looks here.
    async fn person(&self, server: &TestServer) -> Person {
        let home = temporary("client");
        let renewal = self.renewal(&home);
        let mut p = Person::with(Size::new(110, 32), home, Some(renewal));
        p.app.start(Some(server.link()));
        p.sign_up("alice", "Alice").await;
        p.see("Bienvenue").await;
        p
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn installed_from_the_keyboard() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version(999, 1, 0));
    let mut p = publisher.person(&server).await;
    // It is found without being asked for, and stays in sight.
    p.see("Ova 999.1.0 est disponible").await;
    p.see("Ova 999.1.0 ↑ · images").await;
    p.go("mettre à jour");
    p.see("Mettre Ova à jour vers la version 999.1.0 ?").await;
    p.press("esc");
    p.not_see("vers la version").await;
    let program = p.dir.join("ova");
    let installed = || std::fs::read_to_string(&program).unwrap();
    assert_eq!(installed(), "la version installée");

    p.go("mettre à jour");
    p.see("la version 999.1.0 ?").await;
    p.press("enter");
    p.see("Ova 999.1.0 est installé").await;
    assert!(installed().contains("echo ova 999.1.0"));
    p.not_see("↑ · images").await;
    p.press("enter");
    p.calm().await;
    assert_eq!(p.effects.last(), Some(&Effect::Restart(program.clone())));
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_new() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version::current());
    let mut p = publisher.person(&server).await;
    p.go("mettre à jour");
    p.see("Vous avez la dernière version").await;

    // Someone else publishes there, or nobody does any more.
    let list = "# Ova 999.0.0\n";
    std::fs::write(publisher.at.join(SUMS), list).unwrap();
    p.go("mettre à jour");
    p.see("n'est pas signée par les auteurs d'Ova").await;
    std::fs::remove_file(publisher.at.join(SUMS)).unwrap();
    p.go("mettre à jour");
    p.see("Aucune version n'est publiée").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn looking_only_when_wanted() {
    let server = TestServer::start();
    let publisher = Publisher::new();
    publisher.publish(Version(999, 2, 0));
    // Someone who does not want Ova to look.
    let home = temporary("client");
    let config = Config {
        updates: false,
        ..Config::default()
    };
    let path = ova_client::Paths::within(&home);
    config.save(&path.config).unwrap();
    let renewal = publisher.renewal(&home);
    let mut p = Person::with(Size::new(110, 32), home, Some(renewal.clone()));
    p.app.start(Some(server.link()));
    p.sign_up("alice", "Alice").await;
    p.see("Bienvenue").await;
    p.wait(2300).await;
    assert!(!p.screen().contains("999"));
    assert_eq!(State::load(&path.state).unwrap().looked, 0);
    // They still can, themselves.
    p.go("mettre à jour");
    p.see("la version 999.2.0 ?").await;
    p.press("esc");

    // It is remembered the next time, without looking again.
    std::fs::remove_file(publisher.at.join(SUMS)).unwrap();
    let mut p = p.restart_with(renewal).await;
    p.app.start(None);
    p.see("Ova 999.2.0 ↑ · images").await;
}
