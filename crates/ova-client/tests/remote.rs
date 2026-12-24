//! The client's connection against a real server on the loopback interface.

use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ova_auth::SecretKey;
use ova_client::remote::{NetEvent, Remote, TransferError};
use ova_net::{tls, Client, Identity, NetError, Server, ServerAddr};
use ova_proto::{ClientMsg, ErrorCode, MessageTarget, Secret, ServerInfo, ServerMsg};
use ova_server::{serve, Capacity, Db, LogMailer, ServerError, Service, Settings};
use ova_store::BlobStore;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// Only a failing test waits this long: a busy machine must not make one fail.
const SOON: Duration = Duration::from_secs(40);
const PASSWORD: &str = "un bon mot de passe";

type Serving = JoinHandle<Result<(), ServerError>>;

struct TestServer {
    identity: Identity,
    service: Service,
    addr: ServerAddr,
    local: SocketAddr,
    running: Option<(oneshot::Sender<()>, Serving)>,
    /// Keeps the port while the server is stopped: that of another test must not
    /// answer in its place.
    kept: Option<UdpSocket>,
    dir: PathBuf,
}

impl TestServer {
    fn start() -> Self {
        let identity = tls::self_signed(vec!["ova".into()]).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "ova-remote-test-{}",
            ova_auth::token::generate_token()
        ));
        let service = Service::new(
            Db::in_memory().unwrap(),
            BlobStore::open(dir.join("blobs")).unwrap(),
            Arc::new(LogMailer::new()),
            SecretKey::generate(),
            Settings {
                require_email: false,
                max_attachment_bytes: 4 << 20,
                ..Settings::default()
            },
        );
        let mut s = Self {
            identity,
            service,
            addr: ServerAddr::new("127.0.0.1", 0),
            local: "127.0.0.1:0".parse().unwrap(),
            running: None,
            kept: None,
            dir,
        };
        s.resume();
        s
    }

    /// (Re)start on the same port, with the same identity and data.
    fn resume(&mut self) {
        self.kept = None;
        let server = (0..100)
            .find_map(|_| {
                Server::bind(self.local, &self.identity)
                    .map_err(|_| std::thread::sleep(Duration::from_millis(20)))
                    .ok()
            })
            .expect("the port is free again");
        self.local = server.local_addr().unwrap();
        self.addr.port = self.local.port();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(serve(
            server,
            self.service.clone(),
            Capacity::default(),
            async {
                let _ = stopped.await;
            },
        ));
        self.running = Some((stop, task));
    }

    async fn stop(&mut self) {
        let (stop, task) = self.running.take().unwrap();
        let _ = stop.send(());
        timeout(SOON, task).await.unwrap().unwrap().unwrap();
        self.kept = UdpSocket::bind(self.local).ok();
    }

    fn client(&self, token: Option<String>) -> Peer {
        let (tx, events) = mpsc::channel(256);
        let pin = self.identity.fingerprint();
        let token = token.map(Secret::from);
        Peer {
            remote: Remote::start(self.addr.clone(), pin, token, tx).unwrap(),
            events,
        }
    }

    async fn user(&self, handle: &str) -> (Peer, u64, String) {
        let mut p = self.client(None);
        p.connected().await;
        let email = format!("{handle}@example.com");
        let register = ClientMsg::Register {
            email: email.clone(),
            handle: handle.into(),
            display_name: String::new(),
            password: PASSWORD.to_string().into(),
        };
        p.remote.request(register).await.unwrap();
        let login = ClientMsg::Login {
            email,
            password: PASSWORD.to_string().into(),
            device: "test".into(),
        };
        match p.remote.request(login).await.unwrap() {
            ServerMsg::LoginOk { session } => {
                p.remote.set_token(Some(session.token.clone().into()));
                (p, session.user.id, session.token)
            }
            other => panic!("{other:?}"),
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Peer {
    remote: Remote,
    events: mpsc::Receiver<NetEvent>,
}

impl Peer {
    async fn next(&mut self) -> NetEvent {
        timeout(SOON, self.events.recv())
            .await
            .expect("something in time")
            .expect("still running")
    }

    /// Wait for what `pick` selects, ignoring the rest.
    async fn until<T>(&mut self, mut pick: impl FnMut(NetEvent) -> Option<T>) -> T {
        loop {
            if let Some(t) = pick(self.next().await) {
                return t;
            }
        }
    }

    async fn connected(&mut self) -> (ServerInfo, Option<Box<ServerMsg>>) {
        self.until(|e| match e {
            NetEvent::Connected { info, sync, .. } => Some((info, sync)),
            _ => None,
        })
        .await
    }

    async fn dm(&self, user: u64) -> MessageTarget {
        match self.remote.request(ClientMsg::OpenDm { user }).await {
            Ok(ServerMsg::DmOpened { dm }) => MessageTarget::Dm(dm.id),
            other => panic!("{other:?}"),
        }
    }
}

fn say(target: MessageTarget, body: &str) -> ClientMsg {
    ClientMsg::SendMessage {
        target,
        body: body.into(),
        attachments: vec![],
        reply_to: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replies_and_events_come_in_order() {
    let server = TestServer::start();
    let (mut a, _, _) = server.user("alice").await;
    let (mut b, bob, _) = server.user("bob").await;
    let target = a.dm(bob).await;
    let ids: Vec<_> = (0..5)
        .map(|i| a.remote.send(say(target, &format!("{i}"))).unwrap())
        .collect();
    for id in ids {
        let (got, msg) = a
            .until(|e| match e {
                NetEvent::Reply { id, msg } => Some((id, msg)),
                _ => None,
            })
            .await;
        assert_eq!(got, id);
        assert!(matches!(msg, ServerMsg::Message { .. }));
    }
    for i in 0..5 {
        let body = b
            .until(|e| match e {
                NetEvent::Event(ServerMsg::Message { msg }) => Some(msg.body),
                _ => None,
            })
            .await;
        assert_eq!(body, i.to_string());
    }
    let stats = a.remote.stats().unwrap();
    assert!(stats.sent > 0 && stats.rtt < Duration::from_secs(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_client_comes_back_after_the_server_restarts() {
    let mut server = TestServer::start();
    let (mut a, alice, _) = server.user("alice").await;
    server.stop().await;
    let why = a
        .until(|e| match e {
            NetEvent::Disconnected { why, retry } => Some((why, retry)),
            _ => None,
        })
        .await;
    assert!(why.1.is_some(), "{why:?}");
    assert!(a.remote.request(ClientMsg::Ping).await.is_err());
    assert!(a.remote.send(ClientMsg::Ping).is_none());

    server.resume();
    let (info, sync) = a.connected().await;
    assert!(!info.email_verification);
    let sync = *sync.expect("still logged in, with everything");
    assert!(matches!(sync, ServerMsg::Synced { user, .. } if user.id == alice));
    assert_eq!(a.remote.request(ClientMsg::Ping).await, Ok(ServerMsg::Pong));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_session_asks_for_a_new_login() {
    let server = TestServer::start();
    let (mut phone, _, token) = server.user("alice").await;
    let mut laptop = server.client(Some(token.clone()));
    assert!(laptop.connected().await.1.is_some());
    // Logging out on one side ends the session both were using.
    phone.remote.request(ClientMsg::Logout).await.unwrap();
    laptop
        .until(|e| matches!(e, NetEvent::SessionExpired).then_some(()))
        .await;
    assert!(laptop.connected().await.1.is_none(), "back, but anonymous");
    let r = laptop.remote.request(ClientMsg::Sync).await.unwrap();
    assert!(matches!(r, ServerMsg::Error { code, .. } if code == ErrorCode::NotAuthenticated));

    // An old token found on disk ends the same way.
    let mut later = server.client(Some(token));
    later
        .until(|e| matches!(e, NetEvent::SessionExpired).then_some(()))
        .await;
    assert!(later.connected().await.1.is_none());
    phone.remote.close().await;
    while let Some(e) = phone.events.recv().await {
        drop(e); // the channel closes: the background task is gone
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_impostor_is_not_spoken_to() {
    let server = TestServer::start();
    assert_eq!(
        Client::probe(&server.addr).await.unwrap(),
        server.identity.fingerprint()
    );
    let other = tls::self_signed(vec!["ova".into()]).unwrap().fingerprint();
    let (tx, mut events) = mpsc::channel(16);
    let token = Some(Secret::from("secret".to_string()));
    let _remote = Remote::start(server.addr.clone(), other, token, tx).unwrap();
    assert!(matches!(events.recv().await, Some(NetEvent::Connecting)));
    match timeout(SOON, events.recv()).await.unwrap().unwrap() {
        NetEvent::Disconnected { why, retry } => {
            assert!(matches!(why, NetError::WrongCertificate), "{why:?}");
            assert_eq!(retry, None, "left to the user");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_of_all_sizes_make_the_trip() {
    let server = TestServer::start();
    let (a, _, _) = server.user("alice").await;
    let (b, bob, _) = server.user("bob").await;
    let target = a.dm(bob).await;
    for size in [1usize, 100_000, 2_500_000] {
        let data: Vec<u8> = (0..size).map(|i| (i * 7 + i / 256) as u8).collect();
        let from = server.dir.join(format!("envoi {size}.PNG"));
        std::fs::write(&from, &data).unwrap();
        let steps = std::sync::Mutex::new(Vec::new());
        let file = a
            .remote
            .upload(&from, |done, total| {
                steps.lock().unwrap().push((done, total));
                true
            })
            .await
            .unwrap();
        assert_eq!(file.mime, "image/png");
        let steps = steps.into_inner().unwrap();
        assert!(steps.is_sorted());
        assert_eq!(steps.last(), Some(&(size as u64, size as u64)));
        // Again, from the other side: proving is enough.
        let same = b.remote.upload(&from, |_, _| true).await.unwrap();
        assert_eq!(same, file);

        let msg = ClientMsg::SendMessage {
            target,
            body: String::new(),
            attachments: vec![file.clone()],
            reply_to: None,
        };
        let ServerMsg::Message { msg } = a.remote.request(msg).await.unwrap() else {
            panic!("not sent");
        };
        let to = server.dir.join("recu").join(format!("{size}.png"));
        b.remote
            .download(msg.id, &file.hash, &to, |_, _| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), data);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_content_several_times_at_once() {
    let server = TestServer::start();
    let (a, _, _) = server.user("alice").await;
    // Within a message, and on a stream of its own.
    for size in [500, 3 << 20] {
        let files = ["un", "deux", "trois"].map(|name| server.dir.join(format!("{name}{size}")));
        for file in &files {
            std::fs::write(file, vec![7; size]).unwrap();
        }
        let send = |i: usize| a.remote.upload(&files[i], |_, _| true);
        let (one, two, three) = tokio::join!(send(0), send(1), send(2));
        let (one, two, three) = (one.unwrap(), two.unwrap(), three.unwrap());
        assert!(one.hash == two.hash && two.hash == three.hash);
        assert_eq!(two.name, format!("deux{size}"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_given_up_can_begin_again_at_once() {
    let server = TestServer::start();
    let (a, _, _) = server.user("alice").await;
    let file = server.dir.join("gros");
    std::fs::write(&file, vec![9; 3 << 20]).unwrap();
    let sent = std::sync::atomic::AtomicU64::new(0);
    let begun = tokio::sync::Notify::new();
    let gave_up = a.remote.upload(&file, |done, _| {
        sent.store(done, std::sync::atomic::Ordering::Relaxed);
        begun.notify_one();
        false
    });
    let again = async {
        begun.notified().await;
        a.remote.upload(&file, |_, _| true).await
    };
    let (gave_up, again) = tokio::join!(gave_up, again);
    assert!(
        matches!(gave_up, Err(TransferError::GivenUp)),
        "{gave_up:?}"
    );
    assert!(sent.into_inner() < 3 << 20, "the rest did not travel");
    assert_eq!(again.unwrap().size, 3 << 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_transfers_say_why() {
    let server = TestServer::start();
    let (a, _, _) = server.user("alice").await;
    let missing = a
        .remote
        .upload(&server.dir.join("absent"), |_, _| true)
        .await;
    assert!(
        matches!(missing, Err(TransferError::Local(_))),
        "{missing:?}"
    );
    let folder = a.remote.upload(&server.dir, |_, _| true).await;
    assert!(matches!(folder, Err(TransferError::Local(_))), "{folder:?}");
    let big = server.dir.join("gros");
    std::fs::write(&big, vec![0; (4 << 20) + 1]).unwrap();
    let refused = a.remote.upload(&big, |_, _| true).await;
    assert!(
        matches!(&refused, Err(TransferError::Refused(why)) if why.contains("4 Mo")),
        "{refused:?}"
    );
    let dest = server.dir.join("rien");
    let nothing = a
        .remote
        .download(1, &"a".repeat(64), &dest, |_, _| {})
        .await;
    assert!(matches!(nothing, Err(TransferError::Refused(_))));
    assert!(!dest.exists());
}
