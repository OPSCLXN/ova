//! End-to-end: the **M3 Definition of Done**, proven over real QUIC loopback
//! with the real `ova-client` sessions — no terminal.
//!
//! One run exercises the whole M3 feature set end to end: create a server,
//! manage roles (create + assign), share an image into a channel through the
//! content-addressed handshake, and then **re-send the identical image from a
//! second account with zero bytes uploaded** (dedup via possession proof, not
//! an existence oracle).

use std::net::SocketAddr;
use std::sync::Arc;

use ova_auth::SecretKey;
use ova_client::{Session, Transport};
use ova_net::{tls, Server};
use ova_proto::{Attachment, ClientMsg, MessageTarget, Permissions, ServerMsg, UserId};
use ova_server::{serve, Db, DevMailer, Hub, Mailer, Service};
use ova_store::BlobStore;

/// A running in-process server for one test.
struct TestServer {
    addr: SocketAddr,
    pin: Vec<u8>,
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

async fn start_server() -> TestServer {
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
    let store_dir = std::env::temp_dir().join(format!(
        "ova-m3-store-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let service = Service::new(
        Db::in_memory().unwrap(),
        Arc::new(Hub::new()),
        Arc::new(DevMailer::new()) as Arc<dyn Mailer>,
        BlobStore::open(store_dir).unwrap(),
        SecretKey::generate(),
        "Ova",
        false,
    );
    let task = tokio::spawn(serve(server, service));
    TestServer { addr, pin, task }
}

/// Register then log in (no 2FA, no email gate); returns the session and id.
async fn onboard(t: &Transport, email: &str, handle: &str, pw: &str) -> (Session, UserId) {
    let mut s = t.connect().await.unwrap();
    assert!(
        matches!(
            s.request(ClientMsg::Register {
                email: email.into(),
                handle: handle.into(),
                display_name: handle.into(),
                password: pw.into(),
            })
            .await
            .unwrap(),
            ServerMsg::Registered { .. }
        ),
        "register {handle}"
    );
    match s
        .request(ClientMsg::Login {
            email: email.into(),
            password: pw.into(),
        })
        .await
        .unwrap()
    {
        ServerMsg::LoginOk { session } => (s, session.user.id),
        other => panic!("login {handle}: {other:?}"),
    }
}

/// Await the next delivered `Message` (skipping any other push).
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
async fn m3_definition_of_done() {
    let srv = start_server().await;
    let (mut alice, _alice_id) = onboard(
        &srv.transport(),
        "alice@example.com",
        "alice",
        "correct horse",
    )
    .await;
    let (mut bob, bob_id) =
        onboard(&srv.transport(), "bob@example.com", "bob", "battery staple").await;

    // --- Create a server, read its default channel. ----------------------
    let server = match alice
        .request(ClientMsg::CreateServer {
            name: "La Guilde".into(),
        })
        .await
        .unwrap()
    {
        ServerMsg::ServerCreated { server } => server.id,
        other => panic!("create server: {other:?}"),
    };
    let channel = match alice
        .request(ClientMsg::ListChannels { server })
        .await
        .unwrap()
    {
        ServerMsg::ChannelList { channels, .. } => {
            channels.into_iter().next().expect("a default channel").id
        }
        other => panic!("list channels: {other:?}"),
    };

    // --- Manage roles: create a `mod` role, invite Bob, assign it. --------
    let role = match alice
        .request(ClientMsg::CreateRole {
            server,
            name: "mod".into(),
            color: 0x00ff_8800,
            permissions: Permissions::MANAGE_CHANNELS.union(Permissions::MANAGE_MESSAGES),
        })
        .await
        .unwrap()
    {
        ServerMsg::RoleCreated { role } => role.id,
        other => panic!("create role: {other:?}"),
    };
    let code = match alice
        .request(ClientMsg::CreateInvite { server })
        .await
        .unwrap()
    {
        ServerMsg::InviteCreated { code, .. } => code,
        other => panic!("invite: {other:?}"),
    };
    assert!(
        matches!(
            bob.request(ClientMsg::JoinInvite { code }).await.unwrap(),
            ServerMsg::JoinedServer { .. }
        ),
        "bob joins"
    );
    assert!(
        matches!(
            alice
                .request(ClientMsg::AssignRole {
                    server,
                    member: bob_id,
                    role,
                })
                .await
                .unwrap(),
            ServerMsg::RoleAssigned { .. }
        ),
        "assign role"
    );

    // --- Share an image into the channel (upload path). ------------------
    let image: Vec<u8> = (0..8192u32).map(|i| (i * 7 % 251) as u8).collect();
    let hash = BlobStore::hash_bytes(&image);
    let attachment = Attachment {
        hash: hash.clone(),
        name: "capture.png".into(),
        mime: "image/png".into(),
        size: image.len() as u64,
    };

    match alice
        .request(ClientMsg::AttachOffer {
            hash: hash.clone(),
            size: image.len() as u64,
            mime: "image/png".into(),
            name: "capture.png".into(),
        })
        .await
        .unwrap()
    {
        ServerMsg::AttachNeedUpload { hash: h } => assert_eq!(h, hash),
        other => panic!("first offer should need upload: {other:?}"),
    }
    assert!(
        matches!(
            alice
                .request(ClientMsg::AttachUpload {
                    hash: hash.clone(),
                    bytes: image.clone(),
                })
                .await
                .unwrap(),
            ServerMsg::AttachReady { .. }
        ),
        "upload ready"
    );
    alice
        .send(ClientMsg::SendMessage {
            target: MessageTarget::Channel(channel),
            body: "voici l'image".into(),
            attachments: vec![attachment.clone()],
            nonce: 1,
        })
        .await
        .unwrap();

    // Bob, a channel member, receives it with the attachment intact.
    let at_bob = next_message(&mut bob).await;
    assert_eq!(at_bob.body, "voici l'image");
    assert_eq!(at_bob.attachments.len(), 1);
    assert_eq!(at_bob.attachments[0].hash, hash);
    assert_eq!(at_bob.attachments[0].size, image.len() as u64);
    // Alice gets her own echo (drain it so the next assertions are unambiguous).
    let _ = next_message(&mut alice).await;

    // --- Re-send the identical image from Bob: ZERO upload. --------------
    // The server already holds the blob, so it must challenge, not accept an
    // upload. Bob holds the bytes and proves possession.
    let (offset, len) = match bob
        .request(ClientMsg::AttachOffer {
            hash: hash.clone(),
            size: image.len() as u64,
            mime: "image/png".into(),
            name: "capture.png".into(),
        })
        .await
        .unwrap()
    {
        ServerMsg::AttachChallenge { offset, len, .. } => (offset, len),
        other => panic!("re-send must be challenged, not uploaded: {other:?}"),
    };
    let window = image[offset as usize..(offset + len) as usize].to_vec();
    assert!(
        matches!(
            bob.request(ClientMsg::AttachProof {
                hash: hash.clone(),
                window,
            })
            .await
            .unwrap(),
            ServerMsg::AttachReady { .. }
        ),
        "possession proven (0 bytes uploaded)"
    );
    bob.send(ClientMsg::SendMessage {
        target: MessageTarget::Channel(channel),
        body: "je la renvoie".into(),
        attachments: vec![attachment],
        nonce: 2,
    })
    .await
    .unwrap();

    // Alice receives Bob's re-send, referencing the same content hash.
    let at_alice = next_message(&mut alice).await;
    assert_eq!(at_alice.body, "je la renvoie");
    assert_eq!(at_alice.author, bob_id);
    assert_eq!(at_alice.attachments[0].hash, hash);
}
