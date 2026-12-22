//! In-process tests of the authoritative service layer (no network).
//!
//! These drive [`Service::handle`] directly over in-memory channels, so they
//! exercise the whole account / DM / presence state machine against a real
//! (in-memory) database, fast and deterministically. The QUIC end-to-end path
//! is covered separately by the transport integration test.

use std::sync::Arc;

use ova_auth::{totp, SecretKey};
use ova_proto::{ClientMsg, ErrorCode, ServerMsg, UserId};
use ova_server::{ConnState, Db, DevMailer, Hub, Mailer, Service};
use tokio::sync::mpsc::{self, Receiver, Sender};

/// A test harness around one `Service` and its dev mailer.
struct Harness {
    svc: Service,
    mailer: DevMailer,
}

impl Harness {
    fn new(require_verification: bool) -> Self {
        let mailer = DevMailer::new();
        let svc = Service::new(
            Db::in_memory().unwrap(),
            Arc::new(Hub::new()),
            Arc::new(mailer.clone()) as Arc<dyn Mailer>,
            SecretKey::generate(),
            "Ova",
            require_verification,
        );
        Self { svc, mailer }
    }
}

/// A simulated client connection: an id, its outbox, and its auth state.
struct Conn {
    id: u64,
    tx: Sender<ServerMsg>,
    rx: Receiver<ServerMsg>,
    st: ConnState,
}

impl Conn {
    fn new(id: u64) -> Self {
        let (tx, rx) = mpsc::channel(64);
        Self {
            id,
            tx,
            rx,
            st: ConnState::new(),
        }
    }

    /// Handle one message and return everything that landed in this conn's
    /// outbox (direct replies and hub pushes to this connection).
    async fn step(&mut self, svc: &Service, msg: ClientMsg) -> Vec<ServerMsg> {
        svc.handle(self.id, &self.tx, &mut self.st, msg).await;
        self.drain()
    }

    /// Drain this conn's outbox without handling a new message.
    fn drain(&mut self) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            out.push(m);
        }
        out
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

/// Register + login a user (no email verification required), returning its id.
async fn onboard(h: &Harness, c: &mut Conn, email: &str, handle: &str, pw: &str) -> UserId {
    let r = c.step(&h.svc, register(email, handle, pw)).await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::Registered { .. }]),
        "{r:?}"
    );
    let r = c.step(&h.svc, login(email, pw)).await;
    match r.as_slice() {
        [ServerMsg::LoginOk { session }] => session.user.id,
        other => panic!("expected LoginOk, got {other:?}"),
    }
}

#[tokio::test]
async fn two_users_talk_in_a_dm() {
    let h = Harness::new(false);
    let mut alice = Conn::new(1);
    let mut bob = Conn::new(2);

    onboard(
        &h,
        &mut alice,
        "alice@example.com",
        "alice",
        "correct horse",
    )
    .await;
    let bob_id = onboard(&h, &mut bob, "bob@example.com", "bob", "battery staple").await;

    // Alice finds Bob and opens a DM.
    let r = alice
        .step(
            &h.svc,
            ClientMsg::SearchUser {
                handle: "bob".into(),
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::UserFound { user }] if user.id == bob_id),
        "{r:?}"
    );
    let r = alice.step(&h.svc, ClientMsg::OpenDm { user: bob_id }).await;
    let dm = match r.as_slice() {
        [ServerMsg::DmOpened { dm, participant }] if participant.id == bob_id => *dm,
        other => panic!("expected DmOpened, got {other:?}"),
    };

    // Alice sends a message; both Alice (echo) and Bob (delivery) receive it.
    let r = alice
        .step(
            &h.svc,
            ClientMsg::SendMessage {
                dm,
                body: "salut bob".into(),
                nonce: 1,
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::Message { dm: d, msg }] if *d == dm && msg.body == "salut bob"),
        "alice echo: {r:?}"
    );
    let r = bob.drain();
    assert!(
        matches!(r.as_slice(), [ServerMsg::Message { msg, .. }] if msg.body == "salut bob" && msg.author != bob_id),
        "bob delivery: {r:?}"
    );

    // Bob reads history and sees the one message.
    let r = bob
        .step(
            &h.svc,
            ClientMsg::History {
                dm,
                before: None,
                limit: 50,
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::HistoryPage { messages, more, .. }] if messages.len() == 1 && !*more),
        "{r:?}"
    );
}

#[tokio::test]
async fn totp_is_enforced_and_recovery_codes_work() {
    let h = Harness::new(false);
    let mut c = Conn::new(1);
    onboard(&h, &mut c, "carol@example.com", "carol", "hunter2 hunter2").await;

    // Enroll TOTP.
    let r = c.step(&h.svc, ClientMsg::TotpEnrollBegin).await;
    let secret = match r.as_slice() {
        [ServerMsg::TotpEnrollChallenge { secret_b32, .. }] => secret_b32.clone(),
        other => panic!("expected challenge, got {other:?}"),
    };
    let code = totp::current_code(&secret).unwrap();
    let r = c.step(&h.svc, ClientMsg::TotpEnrollConfirm { code }).await;
    let recovery = match r.as_slice() {
        [ServerMsg::TotpEnrolled { recovery_codes }] => recovery_codes.clone(),
        other => panic!("expected enrolled, got {other:?}"),
    };
    assert_eq!(recovery.len(), 10);

    // A fresh login now demands the second factor.
    let mut c2 = Conn::new(2);
    let r = c2
        .step(&h.svc, login("carol@example.com", "hunter2 hunter2"))
        .await;
    assert!(matches!(r.as_slice(), [ServerMsg::TotpRequired]), "{r:?}");
    // A wrong code is rejected.
    let r = c2
        .step(
            &h.svc,
            ClientMsg::TotpVerify {
                code: "000000".into(),
            },
        )
        .await;
    assert!(
        matches!(
            r.as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::InvalidTotp,
                ..
            }]
        ),
        "{r:?}"
    );
    // The correct current code completes the login.
    let code = totp::current_code(&secret).unwrap();
    let r = c2.step(&h.svc, ClientMsg::TotpVerify { code }).await;
    assert!(matches!(r.as_slice(), [ServerMsg::LoginOk { .. }]), "{r:?}");

    // On yet another login, a recovery code is accepted in place of the TOTP.
    let mut c3 = Conn::new(3);
    let r = c3
        .step(&h.svc, login("carol@example.com", "hunter2 hunter2"))
        .await;
    assert!(matches!(r.as_slice(), [ServerMsg::TotpRequired]), "{r:?}");
    let r = c3
        .step(
            &h.svc,
            ClientMsg::TotpVerify {
                code: recovery[0].clone(),
            },
        )
        .await;
    assert!(matches!(r.as_slice(), [ServerMsg::LoginOk { .. }]), "{r:?}");
}

#[tokio::test]
async fn email_verification_gates_login() {
    let h = Harness::new(true);
    let mut c = Conn::new(1);

    let r = c
        .step(
            &h.svc,
            register("dave@example.com", "dave", "passphrase ok"),
        )
        .await;
    assert!(
        matches!(
            r.as_slice(),
            [ServerMsg::Registered {
                needs_email_verification: true
            }]
        ),
        "{r:?}"
    );

    // Login before verification is refused.
    let r = c
        .step(&h.svc, login("dave@example.com", "passphrase ok"))
        .await;
    assert!(
        matches!(
            r.as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::Unverified,
                ..
            }]
        ),
        "{r:?}"
    );

    // Verify with the token the dev mailer captured, then login succeeds.
    let token = h
        .mailer
        .last_token_for("dave@example.com")
        .expect("token sent");
    let r = c.step(&h.svc, ClientMsg::VerifyEmail { token }).await;
    assert!(matches!(r.as_slice(), [ServerMsg::EmailVerified]), "{r:?}");
    let r = c
        .step(&h.svc, login("dave@example.com", "passphrase ok"))
        .await;
    assert!(matches!(r.as_slice(), [ServerMsg::LoginOk { .. }]), "{r:?}");
}

#[tokio::test]
async fn presence_is_announced_to_dm_peers() {
    let h = Harness::new(false);
    let mut alice = Conn::new(1);
    let mut bob = Conn::new(2);
    onboard(
        &h,
        &mut alice,
        "alice@example.com",
        "alice",
        "correct horse",
    )
    .await;
    let bob_id = onboard(&h, &mut bob, "bob@example.com", "bob", "battery staple").await;

    // Establish a shared DM so they become presence peers.
    alice.step(&h.svc, ClientMsg::OpenDm { user: bob_id }).await;
    let _ = (alice.drain(), bob.drain());

    // Bob drops: Alice is told he went offline.
    h.svc.disconnect(bob.id).await;
    let r = alice.drain();
    assert!(
        matches!(r.as_slice(), [ServerMsg::Presence { user, presence }] if *user == bob_id && matches!(presence, ova_proto::Presence::Offline)),
        "offline announce: {r:?}"
    );

    // Bob reconnects on a new connection and logs in: Alice sees him online,
    // and Bob learns Alice is online.
    let mut bob2 = Conn::new(3);
    let r = bob2
        .step(&h.svc, login("bob@example.com", "battery staple"))
        .await;
    assert!(
        matches!(&r[0], ServerMsg::LoginOk { .. }),
        "bob relogin: {r:?}"
    );
    assert!(
        r.iter().any(|m| matches!(
            m,
            ServerMsg::Presence {
                presence: ova_proto::Presence::Online,
                ..
            }
        )),
        "bob should learn alice is online: {r:?}"
    );
    let r = alice.drain();
    assert!(
        matches!(r.as_slice(), [ServerMsg::Presence { user, presence }] if *user == bob_id && matches!(presence, ova_proto::Presence::Online)),
        "online announce: {r:?}"
    );
}
