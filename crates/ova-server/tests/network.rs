//! The whole server over real QUIC connections on the loopback interface.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ova_auth::SecretKey;
use ova_media::{split_sender, MediaPacket, MediaStream};
use ova_net::{
    tls, Client, CloseCode, Connection, ControlReader, ControlWriter, NetError, Server, ServerAddr,
};
use ova_proto::{
    decode_payload, encode_payload, Attachment, ClientFrame, ClientMsg, MessageTarget, ServerFrame,
    ServerMsg,
};
use ova_server::{serve, Capacity, Db, LogMailer, ServerError, Service, Settings};
use ova_store::BlobStore;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// Only a failing test waits this long: a busy machine must not make one fail.
const SOON: Duration = Duration::from_secs(40);
const PASSWORD: &str = "un bon mot de passe";

struct Running {
    addr: ServerAddr,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<(), ServerError>>,
    dir: std::path::PathBuf,
}

impl Running {
    fn start(capacity: Capacity) -> Self {
        let id = tls::self_signed(vec!["ova".into()]).unwrap();
        let server = Server::bind("127.0.0.1:0".parse().unwrap(), &id).unwrap();
        Self::with(server, &id, capacity)
    }

    fn with(server: Server, id: &tls::Identity, capacity: Capacity) -> Self {
        let mut addr = ServerAddr::new("127.0.0.1", server.local_addr().unwrap().port());
        addr.fingerprint = Some(id.fingerprint());
        let dir = std::env::temp_dir().join(format!(
            "ova-network-test-{}",
            ova_auth::token::generate_token()
        ));
        let service = Service::new(
            Db::in_memory().unwrap(),
            BlobStore::open(&dir).unwrap(),
            Arc::new(LogMailer::new()),
            SecretKey::generate(),
            Settings {
                require_email: false,
                ..Settings::default()
            },
        );
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(serve(server, service, capacity, async {
            let _ = stopped.await;
        }));
        Self {
            addr,
            stop: Some(stop),
            task,
            dir,
        }
    }

    fn client(&self) -> Client {
        Client::new(self.addr.fingerprint.unwrap()).unwrap()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_watches_knows_that_the_socket_was_lost() {
    let id = tls::self_signed(vec!["ova".into()]).unwrap();
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    // As if the system had taken it away.
    server.shutdown().await;
    let mut server = Running::with(server, &id, Capacity::default());
    let ended = timeout(SOON, &mut server.task).await.unwrap().unwrap();
    assert!(matches!(ended, Err(ServerError::SocketLost)), "{ended:?}");
}

struct Wire {
    conn: Connection,
    writer: ControlWriter,
    reader: ControlReader,
    last_id: u32,
    events: VecDeque<ServerMsg>,
    _client: Client,
}

impl Wire {
    async fn open(server: &Running) -> Self {
        let client = server.client();
        let conn = client.connect(&server.addr).await.unwrap().connection;
        Self::over(client, conn).await
    }

    async fn over(client: Client, conn: Connection) -> Self {
        let (writer, reader) = conn.open_control().await.unwrap().into_split();
        Self {
            conn,
            writer,
            reader,
            last_id: 0,
            events: VecDeque::new(),
            _client: client,
        }
    }

    async fn user(server: &Running, handle: &str) -> (Self, u64, String) {
        let mut w = Self::open(server).await;
        let email = format!("{handle}@example.com");
        w.ask(ClientMsg::Register {
            email: email.clone(),
            handle: handle.into(),
            display_name: String::new(),
            password: PASSWORD.to_string().into(),
        })
        .await;
        let login = ClientMsg::Login {
            email,
            password: PASSWORD.to_string().into(),
            device: "réseau".into(),
        };
        let ServerMsg::LoginOk { session } = w.ask(login).await else {
            panic!("login refused");
        };
        (w, session.user.id, session.token)
    }

    async fn send(&mut self, msg: ClientMsg) -> u32 {
        self.last_id += 1;
        let frame = ClientFrame {
            id: self.last_id,
            msg,
        };
        self.writer
            .send(&encode_payload(&frame).unwrap())
            .await
            .unwrap();
        self.last_id
    }

    async fn frame(&mut self) -> ServerFrame {
        let payload = timeout(SOON, self.reader.recv())
            .await
            .expect("an answer in time")
            .unwrap()
            .expect("an open stream");
        decode_payload(&payload).unwrap()
    }

    async fn ask(&mut self, msg: ClientMsg) -> ServerMsg {
        let id = self.send(msg).await;
        loop {
            let f = self.frame().await;
            if f.re == Some(id) {
                return f.msg;
            }
            assert_eq!(f.re, None);
            self.events.push_back(f.msg);
        }
    }

    async fn event(&mut self) -> ServerMsg {
        match self.events.pop_front() {
            Some(e) => e,
            None => self.frame().await.msg,
        }
    }

    /// Open a conversation with someone who is online.
    async fn dm(&mut self, user: u64) -> MessageTarget {
        let target = match self.ask(ClientMsg::OpenDm { user }).await {
            ServerMsg::DmOpened { dm } => MessageTarget::Dm(dm.id),
            other => panic!("{other:?}"),
        };
        let here = self.event().await;
        assert!(matches!(here, ServerMsg::Presence { user: u, .. } if u == user));
        target
    }

    /// How the server ends this connection.
    async fn ending(&self) -> NetError {
        timeout(SOON, self.conn.closed()).await.expect("an end")
    }
}

fn closed_for(e: &NetError, code: CloseCode) -> bool {
    matches!(e, NetError::Closed(c) if *c == code)
}

#[tokio::test]
async fn a_large_file_goes_from_one_person_to_another() {
    let server = Running::start(Capacity::default());
    let (mut a, _, _) = Wire::user(&server, "alice").await;
    let (mut b, bob, _) = Wire::user(&server, "bob").await;
    let target = a.dm(bob).await;
    let data: Vec<u8> = (0..3_000_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    let hash = BlobStore::hash_bytes(&data);
    let offer = ClientMsg::AttachOffer {
        hash: hash.clone(),
        size: data.len() as u64,
    };

    // A first attempt with corrupted content is refused…
    let ServerMsg::AttachNeedUpload { ticket, .. } = a.ask(offer.clone()).await else {
        panic!();
    };
    let mut wrong = data.clone();
    wrong[1_234_567] ^= 1;
    let mut up = a.conn.open_data(ticket).await.unwrap();
    up.write(wrong.into()).await.unwrap();
    let _ = up.finish().await;
    assert!(matches!(a.event().await, ServerMsg::AttachFailed { hash: h, .. } if h == hash));

    // …the right one goes through.
    let ServerMsg::AttachNeedUpload { ticket, .. } = a.ask(offer).await else {
        panic!();
    };
    let mut up = a.conn.open_data(ticket).await.unwrap();
    for piece in data.chunks(100_000) {
        up.write(Bytes::copy_from_slice(piece)).await.unwrap();
    }
    up.finish().await.unwrap();
    assert_eq!(
        a.event().await,
        ServerMsg::AttachReady { hash: hash.clone() }
    );
    let send = ClientMsg::SendMessage {
        target,
        body: String::new(),
        attachments: vec![Attachment {
            hash: hash.clone(),
            name: "gros.bin".into(),
            mime: "application/octet-stream".into(),
            size: 0,
        }],
        reply_to: None,
    };
    let ServerMsg::Message { msg } = a.ask(send).await else {
        panic!();
    };

    let fetch = ClientMsg::AttachFetch {
        message: msg.id,
        hash: hash.clone(),
    };
    let ServerMsg::AttachStream { size, ticket, .. } = b.ask(fetch).await else {
        panic!();
    };
    assert_eq!(size, data.len() as u64);
    b.conn.allow_data_streams(4);
    let mut down = timeout(SOON, b.conn.accept_data()).await.unwrap().unwrap();
    assert_eq!(down.ticket().await.unwrap(), ticket);
    let mut got = Vec::new();
    while let Some(piece) = down.read().await.unwrap() {
        got.extend_from_slice(&piece);
    }
    assert_eq!(BlobStore::hash_bytes(&got), hash);
}

#[tokio::test]
async fn sound_travels_through_the_server() {
    let server = Running::start(Capacity::default());
    let (mut a, alice, _) = Wire::user(&server, "alice").await;
    let (mut b, bob, _) = Wire::user(&server, "bob").await;
    let target = a.dm(bob).await;
    a.ask(ClientMsg::JoinVoice { target }).await;
    b.ask(ClientMsg::JoinVoice { target }).await;
    let packet = MediaPacket {
        stream: MediaStream::Audio,
        seq: 7,
        timestamp: 960,
        marker: true,
        last: false,
        payload: vec![42; 120],
    };
    // Datagrams may be lost, even here: send a few.
    for _ in 0..5 {
        a.conn.send_datagram(packet.encode().into()).unwrap();
    }
    let got = timeout(SOON, b.conn.recv_datagram())
        .await
        .unwrap()
        .unwrap();
    let (from, rest) = split_sender(&got).unwrap();
    assert_eq!(from, alice, "the server vouches for the sender");
    assert_eq!(MediaPacket::decode(rest).unwrap(), packet);
}

#[tokio::test]
async fn a_known_client_resumes_without_waiting() {
    let server = Running::start(Capacity::default());
    let (mut a, alice, token) = Wire::user(&server, "alice").await;
    a.ask(ClientMsg::Ping).await;
    let client = a._client;
    a.conn.close(CloseCode::Normal);

    let dialed = client.connect(&server.addr).await.unwrap();
    let early = dialed.early.expect("a session to resume");
    let mut w = Wire::over(client, dialed.connection).await;
    let resume = ClientMsg::ResumeSession {
        token: token.into(),
    };
    let r = w.ask(resume).await;
    assert!(matches!(r, ServerMsg::SessionResumed { user } if user.id == alice));
    assert!(early.accepted().await, "sent with the very first packet");
    // Requests that change something work once the handshake is done.
    let r = w
        .ask(ClientMsg::CreateServer {
            name: "Vite".into(),
        })
        .await;
    assert!(matches!(r, ServerMsg::ServerCreated { .. }));
}

#[tokio::test]
async fn nonsense_ends_the_connection() {
    let server = Running::start(Capacity::default());
    // Not a message at all.
    let mut w = Wire::open(&server).await;
    w.writer.send(&[0xFF; 40]).await.unwrap();
    assert!(closed_for(&w.ending().await, CloseCode::Protocol));
    // Far too large for someone who has not logged in.
    let mut w = Wire::open(&server).await;
    let _ = w.writer.send(&vec![0; 100_000]).await;
    assert!(closed_for(&w.ending().await, CloseCode::Protocol));
    // The others are not affected.
    let mut w = Wire::open(&server).await;
    assert_eq!(w.ask(ClientMsg::Ping).await, ServerMsg::Pong);
}

#[tokio::test]
async fn one_address_cannot_take_every_place() {
    let server = Running::start(Capacity {
        total: 100,
        per_network: 3,
    });
    let mut open = Vec::new();
    for _ in 0..3 {
        let mut w = Wire::open(&server).await;
        w.ask(ClientMsg::Ping).await;
        open.push(w);
    }
    let client = server.client();
    assert!(client.connect(&server.addr).await.is_err());
    // A place freed can be used again.
    let gone = open.pop().unwrap();
    gone.conn.close(CloseCode::Normal);
    let mut back = None;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        back = server.client().connect(&server.addr).await.ok();
        if back.is_some() {
            break;
        }
    }
    assert!(back.is_some());
}

#[tokio::test]
async fn stopping_says_goodbye() {
    let mut server = Running::start(Capacity::default());
    let (a, _, _) = Wire::user(&server, "alice").await;
    server.stop.take().unwrap().send(()).unwrap();
    assert!(closed_for(&a.ending().await, CloseCode::Shutdown));
    let ended = timeout(SOON, &mut server.task).await.unwrap();
    ended.unwrap().unwrap();
}

#[tokio::test]
async fn ending_a_session_closes_its_connection() {
    let server = Running::start(Capacity::default());
    let (mut a, _, token) = Wire::user(&server, "alice").await;
    let mut phone = Wire::open(&server).await;
    phone
        .ask(ClientMsg::Login {
            email: "alice@example.com".into(),
            password: PASSWORD.to_string().into(),
            device: "téléphone".into(),
        })
        .await;
    let ServerMsg::SessionList { sessions } = phone.ask(ClientMsg::ListSessions).await else {
        panic!();
    };
    let first = sessions.iter().find(|s| !s.current).unwrap().id;
    phone.ask(ClientMsg::RevokeSession { session: first }).await;
    assert!(closed_for(&a.ending().await, CloseCode::SessionEnded));
    let _ = a.reader.recv().await;
    let mut again = Wire::open(&server).await;
    let r = again
        .ask(ClientMsg::ResumeSession {
            token: token.into(),
        })
        .await;
    assert!(matches!(r, ServerMsg::Error { .. }));
}
