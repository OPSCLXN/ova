//! In-process tests of the authoritative service layer (no network).
//!
//! These drive [`Service::handle`] directly over in-memory channels, so they
//! exercise the whole account / DM / presence state machine against a real
//! (in-memory) database, fast and deterministically. The QUIC end-to-end path
//! is covered separately by the transport integration test.

use std::sync::Arc;

use ova_auth::{totp, SecretKey};
use ova_proto::{
    ChannelId, ChannelKind, ClientMsg, ErrorCode, MessageTarget, OverrideTarget, Permissions,
    ServerMsg, UserId, VideoSource,
};
use ova_server::{ConnState, Db, DevMailer, Hub, Mailer, Service, MEDIA_OUTBOX_CAPACITY};
use ova_store::BlobStore;
use tokio::sync::mpsc::{self, Receiver, Sender};

/// A fresh, process-unique content store for a test harness.
fn unique_store() -> BlobStore {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("ova-test-store-{}-{nanos}-{n}", std::process::id()));
    BlobStore::open(dir).unwrap()
}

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
            unique_store(),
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
                target: MessageTarget::Dm(dm),
                body: "salut bob".into(),
                attachments: Vec::new(),
                nonce: 1,
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::Message { msg }] if msg.target == MessageTarget::Dm(dm) && msg.body == "salut bob"),
        "alice echo: {r:?}"
    );
    let r = bob.drain();
    assert!(
        matches!(r.as_slice(), [ServerMsg::Message { msg }] if msg.body == "salut bob" && msg.author != bob_id),
        "bob delivery: {r:?}"
    );

    // Bob reads history and sees the one message.
    let r = bob
        .step(
            &h.svc,
            ClientMsg::History {
                target: MessageTarget::Dm(dm),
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

#[tokio::test]
async fn guilds_roles_and_permissions_are_enforced() {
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

    // Alice creates a server; she is the owner (ADMINISTRATOR via `all()`).
    let r = alice
        .step(
            &h.svc,
            ClientMsg::CreateServer {
                name: "Guilde".into(),
            },
        )
        .await;
    let server = match r.as_slice() {
        [ServerMsg::ServerCreated { server }] if server.owner == 1 => server.id,
        other => panic!("create server: {other:?}"),
    };

    // A default `general` text channel was created with the server.
    let r = alice.step(&h.svc, ClientMsg::ListChannels { server }).await;
    let general = match r.as_slice() {
        [ServerMsg::ChannelList { channels, .. }]
            if channels.len() == 1 && channels[0].name == "general" =>
        {
            channels[0].id
        }
        other => panic!("list channels: {other:?}"),
    };

    // Owner may create a channel (has MANAGE_CHANNELS).
    let r = alice
        .step(
            &h.svc,
            ClientMsg::CreateChannel {
                server,
                kind: ChannelKind::Text,
                name: "annonces".into(),
                topic: "les annonces".into(),
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::ChannelCreated { .. }]),
        "owner channel: {r:?}"
    );

    // Alice invites Bob; Bob joins with the code.
    let r = alice.step(&h.svc, ClientMsg::CreateInvite { server }).await;
    let code = match r.as_slice() {
        [ServerMsg::InviteCreated { code, .. }] => code.clone(),
        other => panic!("invite: {other:?}"),
    };
    let r = bob.step(&h.svc, ClientMsg::JoinInvite { code }).await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::JoinedServer { server: s }] if s.id == server),
        "join: {r:?}"
    );

    // Bob (only `@everyone`) may post to the channel, and Alice — a member —
    // receives the fan-out.
    let r = bob
        .step(
            &h.svc,
            ClientMsg::SendMessage {
                target: MessageTarget::Channel(general),
                body: "coucou".into(),
                attachments: Vec::new(),
                nonce: 1,
            },
        )
        .await;
    assert!(
        r.iter()
            .any(|m| matches!(m, ServerMsg::Message { msg } if msg.body == "coucou")),
        "bob echo: {r:?}"
    );
    let r = alice.drain();
    assert!(
        r.iter().any(|m| matches!(m, ServerMsg::Message { msg }
            if msg.body == "coucou" && msg.author == bob_id)),
        "alice fan-out: {r:?}"
    );

    // Bob lacks MANAGE_CHANNELS → cannot create a channel.
    let r = bob
        .step(
            &h.svc,
            ClientMsg::CreateChannel {
                server,
                kind: ChannelKind::Text,
                name: "pirate".into(),
                topic: String::new(),
            },
        )
        .await;
    assert!(
        matches!(
            r.as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }]
        ),
        "bob channel denied: {r:?}"
    );

    // Bob lacks MANAGE_ROLES → cannot create a role.
    let r = bob
        .step(
            &h.svc,
            ClientMsg::CreateRole {
                server,
                name: "pirate".into(),
                color: 0,
                permissions: Permissions::MANAGE_CHANNELS,
            },
        )
        .await;
    assert!(
        matches!(
            r.as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }]
        ),
        "bob role denied: {r:?}"
    );

    // Alice creates a `mod` role granting MANAGE_CHANNELS and assigns it to Bob.
    let r = alice
        .step(
            &h.svc,
            ClientMsg::CreateRole {
                server,
                name: "mod".into(),
                color: 0x0033_66ff,
                permissions: Permissions::MANAGE_CHANNELS,
            },
        )
        .await;
    let role = match r.as_slice() {
        [ServerMsg::RoleCreated { role }] => role.id,
        other => panic!("create role: {other:?}"),
    };
    let r = alice
        .step(
            &h.svc,
            ClientMsg::AssignRole {
                server,
                member: bob_id,
                role,
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::RoleAssigned { .. }]),
        "assign: {r:?}"
    );

    // Bob can now create a channel...
    let r = bob
        .step(
            &h.svc,
            ClientMsg::CreateChannel {
                server,
                kind: ChannelKind::Voice,
                name: "vocal".into(),
                topic: String::new(),
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::ChannelCreated { channel }] if channel.kind == ChannelKind::Voice),
        "bob channel now allowed: {r:?}"
    );

    // ...but still cannot manage roles (MANAGE_CHANNELS ≠ MANAGE_ROLES): no
    // privilege escalation.
    let r = bob
        .step(
            &h.svc,
            ClientMsg::CreateRole {
                server,
                name: "x".into(),
                color: 0,
                permissions: Permissions::empty(),
            },
        )
        .await;
    assert!(
        matches!(
            r.as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }]
        ),
        "bob still cannot manage roles: {r:?}"
    );

    // A non-member cannot even list the channels.
    let mut carol = Conn::new(3);
    onboard(
        &h,
        &mut carol,
        "carol@example.com",
        "carol",
        "stapler horse",
    )
    .await;
    let r = carol.step(&h.svc, ClientMsg::ListChannels { server }).await;
    assert!(
        matches!(
            r.as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }]
        ),
        "non-member denied: {r:?}"
    );
}

#[tokio::test]
async fn group_dm_delivers_to_every_participant() {
    let h = Harness::new(false);
    let mut alice = Conn::new(1);
    let mut bob = Conn::new(2);
    let mut carol = Conn::new(3);
    let mut dave = Conn::new(4);
    onboard(
        &h,
        &mut alice,
        "alice@example.com",
        "alice",
        "correct horse",
    )
    .await;
    let bob_id = onboard(&h, &mut bob, "bob@example.com", "bob", "battery staple").await;
    let carol_id = onboard(
        &h,
        &mut carol,
        "carol@example.com",
        "carol",
        "stapler horse",
    )
    .await;
    onboard(&h, &mut dave, "dave@example.com", "dave", "purple monkey").await;

    // Alice creates a named group with Bob and Carol.
    let r = alice
        .step(
            &h.svc,
            ClientMsg::CreateGroup {
                name: Some("équipe".into()),
                members: vec![bob_id, carol_id],
            },
        )
        .await;
    let dm = match r.as_slice() {
        [ServerMsg::GroupCreated {
            dm,
            name,
            participants,
        }] if participants.len() == 3 && name.as_deref() == Some("équipe") => *dm,
        other => panic!("create group: {other:?}"),
    };
    // Bob and Carol were each notified of the new group.
    assert!(
        matches!(bob.drain().as_slice(), [ServerMsg::GroupCreated { dm: d, .. }] if *d == dm),
        "bob notified"
    );
    assert!(
        matches!(carol.drain().as_slice(), [ServerMsg::GroupCreated { dm: d, .. }] if *d == dm),
        "carol notified"
    );

    // Carol posts; Alice and Bob receive it, Carol gets her echo.
    let r = carol
        .step(
            &h.svc,
            ClientMsg::SendMessage {
                target: MessageTarget::Dm(dm),
                body: "salut l'équipe".into(),
                attachments: Vec::new(),
                nonce: 1,
            },
        )
        .await;
    assert!(
        r.iter()
            .any(|m| matches!(m, ServerMsg::Message { msg } if msg.body == "salut l'équipe")),
        "carol echo: {r:?}"
    );
    for (who, conn) in [("alice", &mut alice), ("bob", &mut bob)] {
        let r = conn.drain();
        assert!(
            r.iter().any(|m| matches!(m, ServerMsg::Message { msg }
                if msg.body == "salut l'équipe" && msg.author == carol_id)),
            "{who} delivery: {r:?}"
        );
    }

    // Dave is not a participant and cannot post to the group.
    let r = dave
        .step(
            &h.svc,
            ClientMsg::SendMessage {
                target: MessageTarget::Dm(dm),
                body: "intrus".into(),
                attachments: Vec::new(),
                nonce: 2,
            },
        )
        .await;
    assert!(
        matches!(
            r.as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::NotFound,
                ..
            }]
        ),
        "non-participant denied: {r:?}"
    );
}

/// Build a client-declared attachment descriptor for `data`.
fn attachment_of(data: &[u8], name: &str) -> ova_proto::Attachment {
    ova_proto::Attachment {
        hash: BlobStore::hash_bytes(data),
        name: name.into(),
        mime: "image/png".into(),
        size: data.len() as u64,
    }
}

#[tokio::test]
async fn attachment_handshake_dedups_and_gcs() {
    let h = Harness::new(false);
    let mut alice = Conn::new(1);
    let mut bob = Conn::new(2);
    let mut carol = Conn::new(3);
    let alice_id = onboard(
        &h,
        &mut alice,
        "alice@example.com",
        "alice",
        "correct horse",
    )
    .await;
    let bob_id = onboard(&h, &mut bob, "bob@example.com", "bob", "battery staple").await;
    onboard(
        &h,
        &mut carol,
        "carol@example.com",
        "carol",
        "stapler horse",
    )
    .await;

    // A DM alice ↔ bob to attach into.
    let r = alice.step(&h.svc, ClientMsg::OpenDm { user: bob_id }).await;
    let dm = match r.as_slice() {
        [ServerMsg::DmOpened { dm, .. }] => *dm,
        other => panic!("open dm: {other:?}"),
    };

    // A pretend image.
    let data: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let att = attachment_of(&data, "cat.png");
    let hash = att.hash.clone();

    // 1) Alice offers the (new) blob → the server asks for an upload.
    let r = alice
        .step(
            &h.svc,
            ClientMsg::AttachOffer {
                hash: hash.clone(),
                size: data.len() as u64,
                mime: "image/png".into(),
                name: "cat.png".into(),
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::AttachNeedUpload { hash: hh }] if *hh == hash),
        "offer (new): {r:?}"
    );

    // 2) Alice uploads the bytes → ready.
    let r = alice
        .step(
            &h.svc,
            ClientMsg::AttachUpload {
                hash: hash.clone(),
                bytes: data.clone(),
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::AttachReady { hash: hh }] if *hh == hash),
        "upload: {r:?}"
    );

    // 3) Alice sends a message referencing it; Bob receives it with the
    //    attachment (server-verified size).
    let r = alice
        .step(
            &h.svc,
            ClientMsg::SendMessage {
                target: MessageTarget::Dm(dm),
                body: "regarde".into(),
                attachments: vec![att.clone()],
                nonce: 1,
            },
        )
        .await;
    assert!(
        r.iter().any(|m| matches!(m, ServerMsg::Message { msg }
            if msg.attachments.len() == 1
                && msg.attachments[0].hash == hash
                && msg.attachments[0].size == data.len() as u64)),
        "alice echo with attachment: {r:?}"
    );
    let r = bob.drain();
    assert!(
        r.iter().any(|m| matches!(m, ServerMsg::Message { msg }
            if msg.author == alice_id && msg.attachments.first().is_some_and(|a| a.hash == hash))),
        "bob delivery with attachment: {r:?}"
    );

    // 4) Bob re-sends the SAME content. Offer → the server already has it, so it
    //    issues a possession challenge instead of accepting an upload.
    let r = bob
        .step(
            &h.svc,
            ClientMsg::AttachOffer {
                hash: hash.clone(),
                size: data.len() as u64,
                mime: "image/png".into(),
                name: "cat.png".into(),
            },
        )
        .await;
    let (offset, len) = match r.as_slice() {
        [ServerMsg::AttachChallenge {
            hash: hh,
            offset,
            len,
        }] if *hh == hash => (*offset, *len),
        other => panic!("offer (existing) should challenge, got {other:?}"),
    };
    // Bob holds the bytes, so he answers the window correctly — zero upload.
    let window = data[offset as usize..(offset + len) as usize].to_vec();
    let r = bob
        .step(
            &h.svc,
            ClientMsg::AttachProof {
                hash: hash.clone(),
                window,
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::AttachReady { hash: hh }] if *hh == hash),
        "proof: {r:?}"
    );

    // 5) Carol, who does NOT hold the bytes, cannot prove possession: the dedup
    //    "skip" is not an existence oracle.
    let r = carol
        .step(
            &h.svc,
            ClientMsg::AttachOffer {
                hash: hash.clone(),
                size: data.len() as u64,
                mime: "image/png".into(),
                name: "cat.png".into(),
            },
        )
        .await;
    let len = match r.as_slice() {
        [ServerMsg::AttachChallenge { len, .. }] => *len,
        other => panic!("carol challenge: {other:?}"),
    };
    let r = carol
        .step(
            &h.svc,
            ClientMsg::AttachProof {
                hash: hash.clone(),
                window: vec![0u8; len as usize], // wrong bytes
            },
        )
        .await;
    assert!(
        matches!(
            r.as_slice(),
            [ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }]
        ),
        "carol cannot prove possession: {r:?}"
    );

    // 6) GC: upload an orphan blob (never referenced by a message), then sweep.
    //    Only the orphan is collected; the referenced blob survives.
    let orphan = b"nobody references me".to_vec();
    let orphan_hash = BlobStore::hash_bytes(&orphan);
    let r = alice
        .step(
            &h.svc,
            ClientMsg::AttachUpload {
                hash: orphan_hash.clone(),
                bytes: orphan,
            },
        )
        .await;
    assert!(
        matches!(r.as_slice(), [ServerMsg::AttachReady { .. }]),
        "{r:?}"
    );
    let removed = h.svc.sweep_blobs().await.unwrap();
    assert_eq!(removed, 1, "exactly the orphan is collected");
}

#[tokio::test]
async fn voice_channel_sfu_forwards_audio_and_respects_mute() {
    let h = Harness::new(false);
    let mut alice = Conn::new(1);
    let mut bob = Conn::new(2);
    let mut carol = Conn::new(3);
    let mut dave = Conn::new(4);
    onboard(
        &h,
        &mut alice,
        "alice@example.com",
        "alice",
        "correct horse",
    )
    .await;
    let bob_id = onboard(&h, &mut bob, "bob@example.com", "bob", "battery staple").await;
    let carol_id = onboard(
        &h,
        &mut carol,
        "carol@example.com",
        "carol",
        "stapler horse",
    )
    .await;
    onboard(&h, &mut dave, "dave@example.com", "dave", "purple monkey").await;

    // Alice makes a server; Bob and Carol join; Dave does not.
    let server = match alice
        .step(
            &h.svc,
            ClientMsg::CreateServer {
                name: "Vocal".into(),
            },
        )
        .await
        .as_slice()
    {
        [ServerMsg::ServerCreated { server }] => server.id,
        other => panic!("create server: {other:?}"),
    };
    let general = match alice
        .step(&h.svc, ClientMsg::ListChannels { server })
        .await
        .as_slice()
    {
        [ServerMsg::ChannelList { channels, .. }] => channels[0].id, // default text channel
        other => panic!("channels: {other:?}"),
    };
    let voice_ch = match alice
        .step(
            &h.svc,
            ClientMsg::CreateChannel {
                server,
                kind: ChannelKind::Voice,
                name: "vocal".into(),
                topic: String::new(),
            },
        )
        .await
        .as_slice()
    {
        [ServerMsg::ChannelCreated { channel }] => channel.id,
        other => panic!("create voice channel: {other:?}"),
    };
    let code = match alice
        .step(&h.svc, ClientMsg::CreateInvite { server })
        .await
        .as_slice()
    {
        [ServerMsg::InviteCreated { code, .. }] => code.clone(),
        other => panic!("invite: {other:?}"),
    };
    bob.step(&h.svc, ClientMsg::JoinInvite { code: code.clone() })
        .await;
    carol.step(&h.svc, ClientMsg::JoinInvite { code }).await;

    // The three join the voice channel; the roster propagates to members.
    alice
        .step(&h.svc, ClientMsg::JoinVoice { channel: voice_ch })
        .await;
    bob.step(&h.svc, ClientMsg::JoinVoice { channel: voice_ch })
        .await;
    let r = carol
        .step(&h.svc, ClientMsg::JoinVoice { channel: voice_ch })
        .await;
    assert!(
        r.iter().any(
            |m| matches!(m, ServerMsg::VoiceState { channel, participants }
            if *channel == voice_ch && participants.len() == 3)
        ),
        "carol sees a 3-person roster: {r:?}"
    );

    // Register each connection's media (datagram) outbox with the SFU.
    let (atx, mut arx) = mpsc::channel(MEDIA_OUTBOX_CAPACITY);
    let (btx, mut brx) = mpsc::channel(MEDIA_OUTBOX_CAPACITY);
    let (ctx, mut crx) = mpsc::channel(MEDIA_OUTBOX_CAPACITY);
    h.svc.media().register(alice.id, atx);
    h.svc.media().register(bob.id, btx);
    h.svc.media().register(carol.id, ctx);

    // Alice speaks: the SFU forwards her datagram to Bob and Carol, not herself.
    let packet = vec![0xA, 0xB, 0xC, 0xD];
    h.svc.relay_media(alice.id, packet.clone());
    assert_eq!(brx.try_recv().ok(), Some(packet.clone()), "bob hears alice");
    assert_eq!(
        crx.try_recv().ok(),
        Some(packet.clone()),
        "carol hears alice"
    );
    assert!(arx.try_recv().is_err(), "alice does not hear herself");

    // Muted, Alice's AUDIO is not forwarded at all. (A tagged audio packet, so
    // the SFU gates it as audio.)
    alice.step(&h.svc, ClientMsg::SetMute { muted: true }).await;
    let audio = vec![0u8, 0, 0, 0, 0, 0, 0, 0, 9]; // 8-byte header, stream 0 = audio
    h.svc.relay_media(alice.id, audio);
    assert!(brx.try_recv().is_err(), "muted alice is silent to bob");
    assert!(crx.try_recv().is_err(), "muted alice is silent to carol");

    // ...but a screen share survives the muted mic: a VIDEO datagram from the
    // same (muted) Alice is still forwarded to her peers.
    alice
        .step(
            &h.svc,
            ClientMsg::SetVideo {
                source: VideoSource::Screen,
                on: true,
            },
        )
        .await;
    let video = vec![1u8, 0, 0, 0, 0, 0, 0, 0, 42]; // 8-byte header, stream 1 = video
    h.svc.relay_media(alice.id, video.clone());
    assert_eq!(
        brx.try_recv().ok(),
        Some(video.clone()),
        "bob sees alice's screen despite her mute"
    );
    assert_eq!(
        crx.try_recv().ok(),
        Some(video),
        "carol sees alice's screen"
    );

    // A non-member cannot join voice; joining a text channel as voice is refused.
    let r = dave
        .step(&h.svc, ClientMsg::JoinVoice { channel: voice_ch })
        .await;
    assert!(
        r.iter().any(|m| matches!(
            m,
            ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }
        )),
        "non-member voice join denied: {r:?}"
    );
    let r = bob
        .step(&h.svc, ClientMsg::JoinVoice { channel: general })
        .await;
    assert!(
        r.iter().any(|m| matches!(
            m,
            ServerMsg::Error {
                code: ErrorCode::Protocol,
                ..
            }
        )),
        "joining a text channel as voice is refused: {r:?}"
    );

    // Carol leaves; the remaining roster shrinks and she is told.
    let r = carol.step(&h.svc, ClientMsg::LeaveVoice).await;
    assert!(
        r.iter()
            .any(|m| matches!(m, ServerMsg::VoiceLeft { channel } if *channel == voice_ch)),
        "carol gets VoiceLeft: {r:?}"
    );
    let _ = (bob_id, carol_id);
}

/// Onboard three users, create a server with a voice channel they all join, and
/// return their connections plus the voice channel id. Each connection's control
/// queue is left drained of the join roster pushes.
async fn three_in_a_voice_call(h: &Harness) -> (Conn, Conn, Conn, ChannelId) {
    let mut alice = Conn::new(1);
    let mut bob = Conn::new(2);
    let mut carol = Conn::new(3);
    onboard(h, &mut alice, "alice@example.com", "alice", "correct horse").await;
    onboard(h, &mut bob, "bob@example.com", "bob", "battery staple").await;
    onboard(h, &mut carol, "carol@example.com", "carol", "stapler horse").await;

    let server = match alice
        .step(
            &h.svc,
            ClientMsg::CreateServer {
                name: "Partage".into(),
            },
        )
        .await
        .as_slice()
    {
        [ServerMsg::ServerCreated { server }] => server.id,
        other => panic!("create server: {other:?}"),
    };
    let voice_ch = match alice
        .step(
            &h.svc,
            ClientMsg::CreateChannel {
                server,
                kind: ChannelKind::Voice,
                name: "vocal".into(),
                topic: String::new(),
            },
        )
        .await
        .as_slice()
    {
        [ServerMsg::ChannelCreated { channel }] => channel.id,
        other => panic!("create voice channel: {other:?}"),
    };
    let code = match alice
        .step(&h.svc, ClientMsg::CreateInvite { server })
        .await
        .as_slice()
    {
        [ServerMsg::InviteCreated { code, .. }] => code.clone(),
        other => panic!("invite: {other:?}"),
    };
    bob.step(&h.svc, ClientMsg::JoinInvite { code: code.clone() })
        .await;
    carol.step(&h.svc, ClientMsg::JoinInvite { code }).await;
    alice
        .step(&h.svc, ClientMsg::JoinVoice { channel: voice_ch })
        .await;
    bob.step(&h.svc, ClientMsg::JoinVoice { channel: voice_ch })
        .await;
    carol
        .step(&h.svc, ClientMsg::JoinVoice { channel: voice_ch })
        .await;
    (alice, bob, carol, voice_ch)
}

#[tokio::test]
async fn screen_share_reaches_every_peer_and_degrades_gracefully() {
    use ova_media::{
        Frame, MediaPacket, RawVideoCodec, VideoCodec, VideoPacketizer, VideoReassembler,
    };
    use std::time::Duration;

    // Drain a peer's media outbox through its own reassembler + decoder, into
    // the frames it can present (terminal-ready).
    fn present(
        rx: &mut Receiver<Vec<u8>>,
        re: &mut VideoReassembler,
        dec: &mut RawVideoCodec,
    ) -> Vec<Frame> {
        let mut frames = Vec::new();
        while let Ok(bytes) = rx.try_recv() {
            let pkt = MediaPacket::decode(&bytes).expect("valid media packet");
            if let Some(done) = re.push(&pkt) {
                frames.push(dec.decode(&done.data).expect("decode frame"));
            }
        }
        frames
    }

    let h = Harness::new(false);
    let (mut alice, bob, carol, _voice_ch) = three_in_a_voice_call(&h).await;

    // Bob and Carol will receive; register their media outboxes.
    let (btx, mut brx) = mpsc::channel(MEDIA_OUTBOX_CAPACITY);
    let (ctx, mut crx) = mpsc::channel(MEDIA_OUTBOX_CAPACITY);
    h.svc.media().register(bob.id, btx);
    h.svc.media().register(carol.id, ctx);

    // Alice starts sharing her screen.
    alice
        .step(
            &h.svc,
            ClientMsg::SetVideo {
                source: VideoSource::Screen,
                on: true,
            },
        )
        .await;

    // Her "screen": a 16×16 RGBA frame. Encode (raw codec) then fragment small
    // enough that it must span several datagrams.
    let (w, ht) = (16u32, 16u32);
    let rgba: Vec<u8> = (0..w * ht * 4).map(|i| (i % 256) as u8).collect();
    let frame = Frame::from_rgba(w, ht, Duration::from_millis(33), rgba).unwrap();
    let mut enc = RawVideoCodec::new();
    let mut pk = VideoPacketizer::new(200);

    let f1 = pk.packetize(&enc.encode(&frame).unwrap(), 33, true);
    assert!(f1.len() > 1, "a screen frame spans several datagrams");

    // Alice relays every fragment; the SFU forwards to Bob and Carol.
    for p in &f1 {
        h.svc.relay_media(alice.id, p.encode());
    }

    let mut bob_re = VideoReassembler::default();
    let mut bob_dec = RawVideoCodec::new();
    let mut carol_re = VideoReassembler::default();
    let mut carol_dec = RawVideoCodec::new();

    let bob_frames = present(&mut brx, &mut bob_re, &mut bob_dec);
    let carol_frames = present(&mut crx, &mut carol_re, &mut carol_dec);
    assert_eq!(bob_frames, vec![frame.clone()], "bob sees alice's screen");
    assert_eq!(carol_frames, vec![frame.clone()], "carol sees it too");
    // Terminal-ready: compositing yields a full RGB buffer to hand to the blitter.
    assert_eq!(
        bob_frames[0].composite_over([0, 0, 0]).len(),
        (w * ht * 3) as usize
    );

    // --- Graceful degradation: a lost fragment drops just that frame. --------
    let frame2 = Frame::transparent(w, ht, Duration::from_millis(66));
    let f2 = pk.packetize(&enc.encode(&frame2).unwrap(), 66, false);
    // Relay frame 2 with ONE fragment missing (simulate datagram loss).
    for p in &f2[..f2.len() - 1] {
        h.svc.relay_media(alice.id, p.encode());
    }
    // A following keyframe arrives whole and recovers the picture.
    let frame3 = Frame::from_rgba(
        w,
        ht,
        Duration::from_millis(99),
        vec![200; (w * ht * 4) as usize],
    )
    .unwrap();
    let f3 = pk.packetize(&enc.encode(&frame3).unwrap(), 99, true);
    for p in &f3 {
        h.svc.relay_media(alice.id, p.encode());
    }

    let bob_more = present(&mut brx, &mut bob_re, &mut bob_dec);
    assert_eq!(
        bob_more,
        vec![frame3],
        "the damaged frame 2 is dropped, the keyframe (frame 3) recovers"
    );
    assert!(
        bob_re.stats().dropped >= 1,
        "the incomplete frame was abandoned, not shown corrupted"
    );
}

#[tokio::test]
async fn channel_permission_overrides_layer_on_roles() {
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

    let server = match alice
        .step(
            &h.svc,
            ClientMsg::CreateServer {
                name: "Perms".into(),
            },
        )
        .await
        .as_slice()
    {
        [ServerMsg::ServerCreated { server }] => server.id,
        other => panic!("create server: {other:?}"),
    };
    let text = match alice
        .step(&h.svc, ClientMsg::ListChannels { server })
        .await
        .as_slice()
    {
        [ServerMsg::ChannelList { channels, .. }] => channels[0].id,
        other => panic!("channels: {other:?}"),
    };
    let everyone = match alice
        .step(&h.svc, ClientMsg::ListRoles { server })
        .await
        .as_slice()
    {
        [ServerMsg::RoleList { roles, .. }] => {
            roles
                .iter()
                .find(|r| r.name == "@everyone")
                .expect("@everyone")
                .id
        }
        other => panic!("roles: {other:?}"),
    };
    let code = match alice
        .step(&h.svc, ClientMsg::CreateInvite { server })
        .await
        .as_slice()
    {
        [ServerMsg::InviteCreated { code, .. }] => code.clone(),
        other => panic!("invite: {other:?}"),
    };
    bob.step(&h.svc, ClientMsg::JoinInvite { code }).await;

    // Helper: does Bob's post land (Message echo) or get refused (Forbidden)?
    async fn bob_can_post(bob: &mut Conn, svc: &Service, channel: ChannelId, nonce: u64) -> bool {
        let r = bob
            .step(
                svc,
                ClientMsg::SendMessage {
                    target: MessageTarget::Channel(channel),
                    body: "coucou".into(),
                    attachments: Vec::new(),
                    nonce,
                },
            )
            .await;
        let ok = r.iter().any(|m| matches!(m, ServerMsg::Message { .. }));
        let denied = r.iter().any(|m| {
            matches!(
                m,
                ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    ..
                }
            )
        });
        assert!(ok ^ denied, "exactly one of post/deny: {r:?}");
        ok
    }

    // 1) Default: @everyone grants SEND_MESSAGES, so Bob can post.
    assert!(
        bob_can_post(&mut bob, &h.svc, text, 1).await,
        "default allow"
    );

    // 2) Deny SEND_MESSAGES to @everyone in this channel → Bob cannot post.
    // (Alice is a member too, so her queue also carries Bob's channel messages;
    // match on *any* reply rather than the exact slice.)
    assert!(alice
        .step(
            &h.svc,
            ClientMsg::SetChannelPermissions {
                channel: text,
                target: OverrideTarget::Role(everyone),
                allow: Permissions::empty(),
                deny: Permissions::SEND_MESSAGES,
            },
        )
        .await
        .iter()
        .any(|m| matches!(m, ServerMsg::ChannelPermissions { .. })));
    assert!(
        !bob_can_post(&mut bob, &h.svc, text, 2).await,
        "@everyone deny blocks Bob"
    );

    // 3) A member override for Bob allowing SEND_MESSAGES wins over the role deny.
    alice
        .step(
            &h.svc,
            ClientMsg::SetChannelPermissions {
                channel: text,
                target: OverrideTarget::Member(bob_id),
                allow: Permissions::SEND_MESSAGES,
                deny: Permissions::empty(),
            },
        )
        .await;
    assert!(
        bob_can_post(&mut bob, &h.svc, text, 3).await,
        "member allow beats role deny"
    );

    // 4) Voice: deny CONNECT to @everyone in a voice channel blocks the join.
    let r = alice
        .step(
            &h.svc,
            ClientMsg::CreateChannel {
                server,
                kind: ChannelKind::Voice,
                name: "vocal".into(),
                topic: String::new(),
            },
        )
        .await;
    let voice = r
        .iter()
        .find_map(|m| match m {
            ServerMsg::ChannelCreated { channel } => Some(channel.id),
            _ => None,
        })
        .expect("voice channel created");
    alice
        .step(
            &h.svc,
            ClientMsg::SetChannelPermissions {
                channel: voice,
                target: OverrideTarget::Role(everyone),
                allow: Permissions::empty(),
                deny: Permissions::CONNECT,
            },
        )
        .await;
    let r = bob
        .step(&h.svc, ClientMsg::JoinVoice { channel: voice })
        .await;
    assert!(
        r.iter().any(|m| matches!(
            m,
            ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }
        )),
        "CONNECT deny blocks voice join: {r:?}"
    );

    // 5) Listing shows the text channel's two overrides.
    let r = alice
        .step(&h.svc, ClientMsg::ListChannelPermissions { channel: text })
        .await;
    let overrides = r
        .iter()
        .find_map(|m| match m {
            ServerMsg::ChannelPermissions { overrides, .. } => Some(overrides),
            _ => None,
        })
        .expect("channel permissions reply");
    assert_eq!(overrides.len(), 2, "@everyone + member override");

    // 6) Anti-escalation: give Bob MANAGE_ROLES; he still cannot grant a bit he
    //    lacks (ADMINISTRATOR), but can set one he holds.
    let r = alice
        .step(
            &h.svc,
            ClientMsg::CreateRole {
                server,
                name: "mod".into(),
                color: 0,
                permissions: Permissions::MANAGE_ROLES,
            },
        )
        .await;
    let role = r
        .iter()
        .find_map(|m| match m {
            ServerMsg::RoleCreated { role } => Some(role.id),
            _ => None,
        })
        .expect("role created");
    alice
        .step(
            &h.svc,
            ClientMsg::AssignRole {
                server,
                member: bob_id,
                role,
            },
        )
        .await;
    let r = bob
        .step(
            &h.svc,
            ClientMsg::SetChannelPermissions {
                channel: text,
                target: OverrideTarget::Role(everyone),
                allow: Permissions::ADMINISTRATOR,
                deny: Permissions::empty(),
            },
        )
        .await;
    assert!(
        r.iter().any(|m| matches!(
            m,
            ServerMsg::Error {
                code: ErrorCode::Forbidden,
                ..
            }
        )),
        "cannot grant ADMINISTRATOR he lacks: {r:?}"
    );
    let r = bob
        .step(
            &h.svc,
            ClientMsg::SetChannelPermissions {
                channel: text,
                target: OverrideTarget::Role(everyone),
                allow: Permissions::MANAGE_ROLES,
                deny: Permissions::empty(),
            },
        )
        .await;
    assert!(
        r.iter()
            .any(|m| matches!(m, ServerMsg::ChannelPermissions { .. })),
        "can grant a permission he holds: {r:?}"
    );
}
