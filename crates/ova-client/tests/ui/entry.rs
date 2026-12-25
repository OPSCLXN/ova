//! Arriving: the first visit, accounts, codes, coming back, leaving.

use ova_auth::totp;
use ova_client::app::Effect;
use ova_net::tls;
use ova_server::Settings;
use ova_term::Size;

use crate::people::{Person, TestServer, PASSWORD};

fn strict() -> TestServer {
    TestServer::with(Settings {
        require_email: true,
        ..Settings::default()
    })
}

/// The six digits an application would show.
fn code(secret: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    totp::code_at(secret, now).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_visit_then_the_following_ones() {
    let server = TestServer::start();
    let mut p = Person::new(Size::new(100, 30));
    p.app.start(None);
    p.see("Où se connecter ?").await;
    p.see("82.66.160.4:24454").await;
    p.press("down enter");
    p.write(&server.addr.to_string());
    p.press("enter");
    // Its identity is shown before anything is sent.
    p.see("Première visite").await;
    let print = server.identity.fingerprint().grouped();
    p.see(&print[..4].join(" ")).await;
    p.see(&print[12..].join(" ")).await;
    p.press("enter");
    p.see("Connexion à Ova").await;
    p.sign_up("alice", "Alice").await;
    p.see("Bienvenue, Alice").await;

    // Next time everything is as it was.
    let mut p = p.restart().await;
    p.app.start(None);
    p.see("Bienvenue, Alice").await;
    assert!(!p.screen().contains("Première visite"));

    // Logging out forgets the session, not the server nor the address.
    p.go("se déconnecter");
    p.see("Se déconnecter ?").await;
    p.press("left enter");
    p.see("Connexion à Ova").await;
    p.see("alice@exemple.fr").await;
    let mut p = p.restart().await;
    p.app.start(None);
    p.see("Où se connecter ?").await;
    p.press("enter");
    p.see("alice@exemple.fr").await;
    p.write("pas le bon mot de passe");
    p.press("enter");
    p.see("incorrect").await;
    p.press("ctrl+u");
    p.write(PASSWORD);
    p.press("enter");
    p.see("Bienvenue, Alice").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_does_not_answer() {
    let mut server = TestServer::start();
    server.stop().await;
    let mut p = Person::new(Size::new(100, 30));
    p.app.start(None);
    p.press("down enter");
    p.write("nulle part");
    p.press("enter");
    p.see("adresse").await;
    p.press("ctrl+u");
    p.write(&server.addr.to_string());
    p.press("enter");
    p.see("Prise de contact").await;
    // Nobody has to wait for that.
    p.press("esc");
    p.see("Où se connecter ?").await;
    p.not_see("Prise de contact").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_changed_identity_is_not_trusted() {
    let mut server = TestServer::start();
    let p = server.person("alice", "Alice").await;
    server.stop().await;
    server.identity = tls::self_signed(vec!["ova".into()]).unwrap();
    server.resume();

    let mut p = p.restart().await;
    p.app.start(None);
    p.see("Ce n'est pas le serveur attendu").await;
    p.press("enter"); // the safe answer is the one Enter gives
    p.see("Où se connecter ?").await;
    p.press("enter");
    p.see("Ce n'est pas le serveur attendu").await;
    p.press("left enter");
    p.see("a changé d'identité").await;
    let print = server.identity.fingerprint().grouped();
    p.see(&print[..4].join(" ")).await;
    p.press("left enter");
    // The old session was for the old server: it is not given to this one.
    p.see("Connexion à Ova").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mistakes_when_creating_an_account() {
    let server = TestServer::start();
    let _bob = server.person("bob", "Bob").await;
    let mut p = Person::new(Size::new(100, 40));
    p.app.start(Some(server.link()));
    p.sign_up("bob", "Un autre Bob").await;
    p.see("Cet identifiant est déjà pris").await;
    // Everything typed is still there, and the keyboard where the mistake is.
    p.write("2");
    p.press("enter enter enter");
    p.see("Cette adresse a déjà un compte").await;
    p.press("home");
    p.write("autre.");
    p.press("enter enter enter enter enter");
    p.see("Bienvenue, Un autre Bob").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_account_confirmed_by_e_mail_then_a_forgotten_password() {
    let server = strict();
    let mut p = Person::new(Size::new(100, 40));
    p.app.start(Some(server.link()));
    p.sign_up("alice", "Alice").await;
    p.see("Un code a été envoyé à alice@exemple.fr").await;
    p.write("000000");
    p.press("enter");
    p.see("code").await;
    p.see("ncorrect").await;
    p.press("ctrl+u");
    let first = server.mailer.last_code_for("alice@exemple.fr").unwrap();
    p.write(&first);
    p.press("enter");
    // No need to type the password again.
    p.see("Bienvenue, Alice").await;

    p.go("se déconnecter");
    p.see("Se déconnecter ?").await;
    p.press("left enter");
    p.see("Mot de passe oublié").await;
    p.press("tab tab tab enter");
    p.see("Un code vous sera envoyé").await;
    p.press("enter");
    p.see("Nouveau mot de passe").await;
    let mut second = first.clone();
    while second == first {
        p.wait(10).await;
        second = server.mailer.last_code_for("alice@exemple.fr").unwrap();
    }
    p.write(&second);
    p.press("enter");
    p.write("un tout autre mot de passe");
    p.press("enter");
    p.write("un tout autre mot de pasSe");
    p.press("enter");
    p.see("ne sont pas les mêmes").await;
    p.press("ctrl+u");
    p.write("un tout autre mot de passe");
    p.press("enter");
    p.see("Bienvenue, Alice").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_asked_again_then_later() {
    let server = strict();
    let mut p = Person::new(Size::new(100, 40));
    p.app.start(Some(server.link()));
    p.sign_up("alice", "Alice").await;
    p.see("Un code a été envoyé à alice@exemple.fr").await;
    let first = server.mailer.last_code_for("alice@exemple.fr").unwrap();
    p.press("tab tab enter");
    p.see("Un nouveau code a été envoyé").await;
    let mut second = first.clone();
    while second == first {
        p.wait(10).await;
        second = server.mailer.last_code_for("alice@exemple.fr").unwrap();
    }
    // Not at hand: nothing is lost by going away.
    p.press("esc");
    p.see("Connexion à Ova").await;
    p.write("alice@exemple.fr");
    p.press("enter");
    p.write(PASSWORD);
    p.press("enter");
    p.see("Vérifier votre adresse").await;
    p.write(&second);
    p.press("enter");
    p.see("Bienvenue, Alice").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_factors() {
    let server = TestServer::start();
    let mut p = server.person("alice", "Alice").await;
    p.resize(110, 44);
    p.go("activer la validation");
    p.write(PASSWORD);
    p.press("enter");
    p.see("Scannez ce code").await;
    assert_eq!(p.pictures(), 1, "the code to scan");
    p.press("c");
    let secret = p
        .effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::Copy(text) => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    p.press("enter");
    p.see("Le code que l'application affiche").await;
    p.write("000000");
    p.press("enter");
    p.see("ncorrect").await;
    p.press("ctrl+u");
    p.write(&code(&secret));
    p.press("enter");
    p.see("Codes de secours").await;
    let screen = p.screen();
    p.press("c");
    let Some(Effect::Copy(codes)) = p.effects.last().cloned() else {
        panic!("copied");
    };
    let codes: Vec<&str> = codes.lines().collect();
    assert!(codes.len() >= 8, "{codes:?}");
    assert!(codes.iter().all(|c| screen.contains(c)));
    p.press("esc");

    p.go("se déconnecter");
    p.press("left enter");
    p.see("Connexion à").await;
    p.write(PASSWORD);
    p.press("enter");
    p.see("Validation en deux étapes").await;
    p.write(codes[0]);
    p.press("enter");
    p.see("Bienvenue, Alice").await;

    p.go("désactiver la validation");
    p.write(PASSWORD);
    p.press("enter");
    p.write(codes[1]);
    p.press("enter");
    p.see("étapes désactivée").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_code_to_scan_shows_without_pictures_too() {
    let server = TestServer::start();
    let mut p = server.person("alice", "Alice").await;
    p.no_pictures();
    p.resize(110, 44);
    p.go("activer la validation");
    p.write(PASSWORD);
    p.press("enter");
    p.see("Scannez ce code").await;
    let screen = p.screen();
    assert_eq!(p.pictures(), 0);
    let blocks = |screen: &str| screen.chars().filter(|c| *c == '▀').count();
    assert!(blocks(&screen) > 600, "{screen}");
    // In the smallest usual window, it goes beside the text.
    p.resize(80, 24);
    let screen = p.screen();
    assert!(blocks(&screen) > 600, "{screen}");
    assert!(screen.contains("continuer"), "{screen}");
    p.resize(60, 20);
    assert_eq!(blocks(&p.screen()), 0, "half a code is no use");
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving() {
    let server = TestServer::start();
    let mut p = Person::new(Size::new(100, 30));
    p.app.start(None);
    p.press("esc");
    p.see("Quitter Ova ?").await;
    p.press("tab enter");
    p.see("Où se connecter ?").await;
    assert!(!p.effects.contains(&Effect::Quit));
    // Elsewhere that key chooses a whole text: what is typed is not lost by accident.
    p.press("down enter");
    p.write("exemple.fr");
    p.press("ctrl+a");
    p.see("Ce que vous remplissiez sera perdu").await;
    assert!(!p.effects.contains(&Effect::Quit));
    p.press("esc");
    p.see("exemple.fr").await;
    p.press("esc");
    p.not_see("Adresse").await;
    p.press("ctrl+a");
    assert!(p.effects.contains(&Effect::Quit), "nothing to lose");

    // A message being written is not lost by accident.
    let mut a = server.person("alice", "Alice").await;
    let _b = server.person("bob", "Bob").await;
    a.go("écrire à quelqu'un");
    a.write("bob");
    a.press("enter");
    a.see("Écrire à Bob").await;
    a.write("je disais donc");
    a.press("ctrl+a");
    a.see("n'est pas envoyé").await;
    assert!(!a.effects.contains(&Effect::Quit));
    a.press("ctrl+a");
    assert!(a.effects.contains(&Effect::Quit), "asked twice, answered");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_server() {
    let one = TestServer::start();
    let two = TestServer::start();
    let mut p = one.person("alice", "Alice d'ici").await;
    p.go("changer de serveur");
    p.see("Où se connecter ?").await;
    p.press("down enter");
    p.write(&two.link().link());
    p.press("enter");
    p.sign_up("alice", "Alice de là").await;
    p.see("Bienvenue, Alice de là").await;
    p.go("changer de serveur");
    p.see("Où se connecter ?").await;
    p.press("down enter");
    p.see("Bienvenue, Alice d'ici").await;
    p.go("changer de serveur");
    p.write("oublier");
    p.see("Oublier Ova").await;
    p.press("enter");
    p.see("Oublier ce serveur ?").await;
    p.press("left enter");
    p.not_see("Oublier ce serveur ?").await;
}
