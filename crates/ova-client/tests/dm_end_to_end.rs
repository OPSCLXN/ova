//! End-to-end: real `ova-client` sessions talking to a real `ova-server` over
//! QUIC loopback. This is the M2 Definition of Done — "two accounts DM via the
//! server, 2FA works, reconnection OK" — proven without a terminal.

use std::net::SocketAddr;
use std::sync::Arc;

use ova_auth::{totp, SecretKey};
use ova_client::{Session, Transport};
use ova_net::{tls, Server};
use ova_proto::{ClientMsg, MessageTarget, ServerMsg, UserId};
use ova_server::{serve, Db, DevMailer, Hub, Mailer, Service};
use ova_store::BlobStore;

/// A running in-process server for one test.
struct TestServer {
    addr: SocketAddr,
    pin: Vec<u8>,
    #[allow(dead_code)] // kept to read captured email tokens when needed
    mailer: DevMailer,
    task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    fn transport(&self) -> Transport {
        Transport::new(self.addr, "localhost", self.pin.clone()).unwrap()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Boot a server bound to an ephemeral loopback port and start serving.
async fn start_server(require_verification: bool) -> TestServer {
    // Quiet unless RUST_LOG is set; handy for diagnosing a failing run.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_test_writer()
        .try_init();
    let id = tls::self_signed(vec!["localhost".into()]).unwrap();
    let pin = id.pin();
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    let addr = server.local_addr().unwrap();
    let mailer = DevMailer::new();
    let store_dir = std::env::temp_dir().join(format!(
        "ova-e2e-store-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let service = Service::new(
        Db::in_memory().unwrap(),
        Arc::new(Hub::new()),
        Arc::new(mailer.clone()) as Arc<dyn Mailer>,
        BlobStore::open(store_dir).unwrap(),
        SecretKey::generate(),
        "Ova",
        require_verification,
    );
    let task = tokio::spawn(serve(server, service));
    TestServer {
        addr,
        pin,
        mailer,
        task,
    }
}

fn register(email: &str, handle: &str, password: &str) -> ClientMsg {
    ClientMsg::Register {
        email: email.to_string(),
        handle: handle.to_string(),
        display_name: handle.to_string(),
        password: password.to_string(),
    }
}

fn login(email: &str, password: &str) -> ClientMsg {
    ClientMsg::Login {
        email: email.to_string(),
        password: password.to_string(),
    }
}

/// Register then log in (no 2FA, no email gate); returns the session and the
/// `(user id, session token)` from the grant.
async fn onboard(t: &Transport, email: &str, handle: &str, pw: &str) -> (Session, UserId, String) {
    let mut s = t.connect().await.unwrap();
    assert!(
        matches!(
            s.request(register(email, handle, pw)).await.unwrap(),
            ServerMsg::Registered { .. }
        ),
        "register {handle}"
    );
    match s.request(login(email, pw)).await.unwrap() {
        ServerMsg::LoginOk { session } => (s, session.user.id, session.token),
        other => panic!("login {handle}: {other:?}"),
    }
}

/// Await the next `Message` on a session, skipping presence and other pushes.
async fn next_message(s: &mut Session) -> ova_proto::ChatMessage {
    let mut skipped = Vec::new();
    match s
        .recv_until(|m| matches!(m, ServerMsg::Message { .. }), &mut skipped)
        .await
    {
        Some(ServerMsg::Message { msg }) => msg,
        other => panic!("expected a Message, got {other:?} (skipped {skipped:?})"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_accounts_dm_via_the_server() {
    let srv = start_server(false).await;
    let ta = srv.transport();
    let tb = srv.transport();

    let (mut alice, alice_id, _) =
        onboard(&ta, "alice@example.com", "alice", "correct horse").await;
    let (mut bob, bob_id, _) = onboard(&tb, "bob@example.com", "bob", "battery staple").await;

    // Alice finds Bob and opens a DM.
    let found = alice
        .request(ClientMsg::SearchUser {
            handle: "bob".into(),
        })
        .await
        .unwrap();
    assert!(
        matches!(found, ServerMsg::UserFound { ref user } if user.id == bob_id),
        "{found:?}"
    );

    let opened = alice
        .request(ClientMsg::OpenDm { user: bob_id })
        .await
        .unwrap();
    let dm = match opened {
        ServerMsg::DmOpened { dm, .. } => dm,
        other => panic!("open dm: {other:?}"),
    };

    // Alice sends; the message reaches Bob through the server, and echoes back
    // to Alice.
    alice
        .send(ClientMsg::SendMessage {
            target: MessageTarget::Dm(dm),
            body: "salut bob".into(),
            attachments: Vec::new(),
            nonce: 1,
        })
        .await
        .unwrap();

    let at_bob = next_message(&mut bob).await;
    assert_eq!(at_bob.body, "salut bob");
    assert_eq!(at_bob.author, alice_id);

    let echo = next_message(&mut alice).await;
    assert_eq!(echo.body, "salut bob");
    assert_eq!(echo.target, MessageTarget::Dm(dm));

    // Bob replies; Alice receives it.
    bob.send(ClientMsg::SendMessage {
        target: MessageTarget::Dm(dm),
        body: "salut alice".into(),
        attachments: Vec::new(),
        nonce: 2,
    })
    .await
    .unwrap();
    let at_alice = next_message(&mut alice).await;
    assert_eq!(at_alice.body, "salut alice");
    assert_eq!(at_alice.author, bob_id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_factor_authentication_works() {
    let srv = start_server(false).await;
    let t = srv.transport();
    let (mut s, _id, _tok) = onboard(&t, "carol@example.com", "carol", "hunter2 hunter2").await;

    // Enroll TOTP on the authenticated session.
    let challenge = s.request(ClientMsg::TotpEnrollBegin).await.unwrap();
    let secret = match challenge {
        ServerMsg::TotpEnrollChallenge { secret_b32, .. } => secret_b32,
        other => panic!("enroll begin: {other:?}"),
    };
    let confirmed = s
        .request(ClientMsg::TotpEnrollConfirm {
            code: totp::current_code(&secret).unwrap(),
        })
        .await
        .unwrap();
    assert!(
        matches!(confirmed, ServerMsg::TotpEnrolled { .. }),
        "{confirmed:?}"
    );

    // A fresh login now requires the second factor.
    let mut s2 = t.connect().await.unwrap();
    assert!(matches!(
        s2.request(login("carol@example.com", "hunter2 hunter2"))
            .await
            .unwrap(),
        ServerMsg::TotpRequired
    ),);
    let ok = s2
        .request(ClientMsg::TotpVerify {
            code: totp::current_code(&secret).unwrap(),
        })
        .await
        .unwrap();
    assert!(
        matches!(ok, ServerMsg::LoginOk { .. }),
        "totp verify: {ok:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnection_resumes_the_session() {
    let srv = start_server(false).await;
    let te = srv.transport();
    let td = srv.transport();

    // Erin stays online throughout.
    let (mut erin, _erin_id, _) = onboard(&te, "erin@example.com", "erin", "erin passphrase").await;
    let (mut dave, _dave_id, dave_token) =
        onboard(&td, "dave@example.com", "dave", "dave passphrase").await;

    // They open a DM and exchange a first message.
    let dm = match erin
        .request(ClientMsg::SearchUser {
            handle: "dave".into(),
        })
        .await
        .unwrap()
    {
        ServerMsg::UserFound { user } => match erin
            .request(ClientMsg::OpenDm { user: user.id })
            .await
            .unwrap()
        {
            ServerMsg::DmOpened { dm, .. } => dm,
            other => panic!("open dm: {other:?}"),
        },
        other => panic!("search: {other:?}"),
    };
    erin.send(ClientMsg::SendMessage {
        target: MessageTarget::Dm(dm),
        body: "before".into(),
        attachments: Vec::new(),
        nonce: 1,
    })
    .await
    .unwrap();
    assert_eq!(next_message(&mut dave).await.body, "before");

    // Dave's connection drops; he reconnects on a new session and resumes with
    // his stored token.
    dave.close();
    let mut dave2 = td.connect().await.unwrap();
    let resumed = dave2
        .request(ClientMsg::ResumeSession { token: dave_token })
        .await
        .unwrap();
    assert!(
        matches!(resumed, ServerMsg::SessionResumed { ref user } if user.handle == "dave"),
        "resume: {resumed:?}"
    );

    // The conversation continues across the reconnection.
    erin.send(ClientMsg::SendMessage {
        target: MessageTarget::Dm(dm),
        body: "after".into(),
        attachments: Vec::new(),
        nonce: 2,
    })
    .await
    .unwrap();
    assert_eq!(next_message(&mut dave2).await.body, "after");
}
