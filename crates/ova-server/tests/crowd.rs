//! Many people at once, over real QUIC connections: everyone hears from everyone, soon.
//!
//! The sizes are modest, for every day. To see how far a computer goes:
//!
//! ```text
//! OVA_CROWD=500 cargo test --release -p ova-server --test crowd -- --nocapture --test-threads=1
//! ```

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ova_auth::{token, SecretKey};
use ova_media::video::{Coded, Cutter};
use ova_media::{split_sender, MediaPacket, MediaStream};
use ova_net::{
    tls, Client, Connection, ControlReader, ControlWriter, NetError, Server, ServerAddr,
};
use ova_proto::{
    decode_payload, encode_payload, ChannelKind, ClientFrame, ClientMsg, MessageTarget,
    ServerFrame, ServerMsg, VideoSource,
};
use ova_server::db::CreateUser;
use ova_server::{serve, Capacity, Db, LogMailer, Service, Settings};
use ova_store::BlobStore;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

/// Everything here ends sooner, even on a slow computer.
const PATIENCE: Duration = Duration::from_secs(60);

/// The name of the server's threads.
const SERVER: &str = "ova-serveur";

/// Attempts that went unanswered.
static AGAIN: AtomicUsize = AtomicUsize::new(0);

/// How long the server has worked, where the system tells.
fn server_work() -> f32 {
    let mut ticks = 0;
    for thread in std::fs::read_dir("/proc/self/task").into_iter().flatten() {
        let stat = std::fs::read_to_string(thread.unwrap().path().join("stat"));
        let stat = stat.unwrap_or_default();
        if let Some((_, rest)) = stat.split_once(&format!("({SERVER}) ")) {
            // In user mode, then in the system, in hundredths of a second.
            let numbers = rest.split(' ').skip(11).take(2);
            ticks += numbers.map(|n| n.parse::<u32>().unwrap()).sum::<u32>();
        }
    }
    ticks as f32 / 100.0
}

fn crowd_size(usual: usize) -> usize {
    let asked = std::env::var("OVA_CROWD").ok();
    asked.and_then(|n| n.parse().ok()).unwrap_or(usual)
}

/// Delays in microseconds, sorted.
struct Delays(Vec<u32>);

impl Delays {
    fn new(mut all: Vec<u32>) -> Self {
        all.sort_unstable();
        Self(all)
    }

    fn part(&self, of_thousand: usize) -> f32 {
        let at = (self.0.len() * of_thousand / 1000).min(self.0.len().saturating_sub(1));
        self.0.get(at).map_or(0.0, |us| *us as f32 / 1000.0)
    }

    fn say(&self, what: &str) {
        println!(
            "{what} : {} reçus, médiane {:.1} ms, 99 % en moins de {:.1} ms, le pire {:.1} ms",
            self.0.len(),
            self.part(500),
            self.part(990),
            self.part(1000),
        );
    }
}

struct Person {
    id: u64,
    conn: Connection,
    writer: ControlWriter,
    reader: ControlReader,
    last_id: u32,
    _client: Client,
}

impl Person {
    async fn arrive(addr: ServerAddr, id: u64, token: String) -> Self {
        let client = Client::new(addr.fingerprint.unwrap()).unwrap();
        let conn = loop {
            match client.connect(&addr).await {
                Ok(dialed) => break dialed.connection,
                // Among thousands, two may be given the same number as they prove their
                // address (quinn draws it from 24 bits). One of them has to come back.
                Err(NetError::Timeout) => AGAIN.fetch_add(1, Ordering::Relaxed),
                Err(e) => panic!("{e}"),
            };
        };
        let (writer, reader) = conn.open_control().await.unwrap().into_split();
        let mut person = Self {
            id,
            conn,
            writer,
            reader,
            last_id: 0,
            _client: client,
        };
        let token = token.into();
        let r = person.ask(ClientMsg::ResumeSession { token }).await;
        assert!(matches!(r, ServerMsg::SessionResumed { .. }), "{r:?}");
        person
    }

    async fn send(&mut self, msg: ClientMsg) -> u32 {
        self.last_id += 1;
        let id = self.last_id;
        let frame = encode_payload(&ClientFrame { id, msg }).unwrap();
        self.writer.send(&frame).await.unwrap();
        id
    }

    async fn frame(&mut self) -> ServerFrame {
        let payload = self.reader.recv().await.unwrap().expect("still connected");
        decode_payload(&payload).unwrap()
    }

    async fn ask(&mut self, msg: ClientMsg) -> ServerMsg {
        let id = self.send(msg).await;
        loop {
            let frame = self.frame().await;
            if frame.re == Some(id) {
                assert!(!matches!(frame.msg, ServerMsg::Error { .. }), "{frame:?}");
                return frame.msg;
            }
        }
    }
}

struct Crowd {
    /// The first owns the server where they all are, if any.
    people: Vec<Person>,
    guild: u64,
    stop: oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl Crowd {
    /// Everyone connects, and is nowhere yet.
    async fn arrive(size: usize) -> Self {
        let identity = tls::self_signed(vec!["ova".into()]).unwrap();
        let fingerprint = identity.fingerprint();
        let db = Db::in_memory().unwrap();
        let dir = std::env::temp_dir().join(format!("ova-crowd-{}", token::generate_token()));
        let service = Service::new(
            db.clone(),
            BlobStore::open(&dir).unwrap(),
            Arc::new(LogMailer::new()),
            SecretKey::generate(),
            Settings::default(),
        );
        let capacity = Capacity {
            total: size,
            per_network: size,
        };
        // On threads of its own, that all these people do not take from it.
        let (stop, stopped) = oneshot::channel();
        let (ready, port) = oneshot::channel();
        let thread = std::thread::spawn(move || {
            let mut runtime = tokio::runtime::Builder::new_multi_thread();
            let runtime = runtime.thread_name(SERVER).worker_threads(4).enable_all();
            runtime.build().unwrap().block_on(async {
                let server = Server::bind("127.0.0.1:0".parse().unwrap(), &identity).unwrap();
                ready.send(server.local_addr().unwrap().port()).unwrap();
                let stop = async {
                    let _ = stopped.await;
                };
                let serving = tokio::spawn(serve(server, service, capacity, stop));
                serving.await.unwrap().unwrap();
            });
            let _ = std::fs::remove_dir_all(dir);
        });
        let mut addr = ServerAddr::new("127.0.0.1", port.await.unwrap());
        addr.fingerprint = Some(fingerprint);

        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let now = now.as_millis() as i64;
        let mut known = Vec::new();
        for i in 0..size {
            // Passwords are slow on purpose: these people are already known.
            let name = format!("p{i:05}");
            let email = format!("{name}@example.com");
            let made = db.create_user(email, name.clone(), name, String::new(), false, now);
            let CreateUser::Ok(id) = made.await.unwrap() else {
                panic!("a new person");
            };
            let secret = token::generate_token();
            let session = db.create_session(id, token::hash_token(&secret), "x".into(), now);
            session.await.unwrap();
            known.push((id, secret));
        }

        let start = Instant::now();
        let mut arriving = JoinSet::new();
        for (i, (id, secret)) in known.into_iter().enumerate() {
            // As after a restart: clients come back within a quarter of a second or so.
            let addr = addr.clone();
            let turn = Duration::from_micros((i * 250_000 / size) as u64);
            arriving.spawn(async move {
                sleep(turn).await;
                Person::arrive(addr, id, secret).await
            });
        }
        let mut people = arriving.join_all().await;
        people.sort_by_key(|p| p.id);
        println!(
            "{size} personnes arrivées en {:.1?}, {} en s'y reprenant : {:.2} s de travail",
            start.elapsed(),
            AGAIN.swap(0, Ordering::Relaxed),
            server_work()
        );
        Self {
            people,
            guild: 0,
            stop,
            thread,
        }
    }

    /// Everyone connects, and joins the same server.
    async fn gather(size: usize) -> Self {
        let mut crowd = Self::arrive(size).await;
        let mut people = std::mem::take(&mut crowd.people);
        let start = Instant::now();
        let name = "La foule".into();
        let ServerMsg::ServerCreated { server } =
            people[0].ask(ClientMsg::CreateServer { name }).await
        else {
            panic!("a server");
        };
        crowd.guild = server.id;
        let invite = ClientMsg::CreateInvite {
            server: server.id,
            expires_in_secs: None,
            max_uses: None,
        };
        let ServerMsg::InviteCreated { code, .. } = people[0].ask(invite).await else {
            panic!("an invitation");
        };
        let mut joining = JoinSet::new();
        let owner = people.remove(0);
        for mut person in people {
            let code = code.clone();
            joining.spawn(async move {
                person.ask(ClientMsg::JoinInvite { code }).await;
                person
            });
        }
        let mut people = joining.join_all().await;
        people.push(owner);
        people.sort_by_key(|p| p.id);
        println!("tous dans le serveur en {:.1?}", start.elapsed());
        crowd.people = people;
        crowd
    }

    /// The channel of this kind that the server has, or a new one.
    async fn channel(&mut self, kind: ChannelKind) -> MessageTarget {
        let server = self.guild;
        let msg = ClientMsg::CreateChannel {
            server,
            kind,
            name: "essai".into(),
            topic: String::new(),
        };
        let ServerMsg::ChannelCreated { channel } = self.people[0].ask(msg).await else {
            panic!("a channel");
        };
        MessageTarget::Channel(channel.id)
    }

    async fn end(self) {
        drop(self.people);
        let _ = self.stop.send(());
        self.thread.join().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn everyone_hears_from_everyone() {
    const EACH: usize = 5;
    let size = crowd_size(60);
    let mut crowd = Crowd::gather(size).await;
    let target = crowd.channel(ChannelKind::Text).await;
    let work = server_work();
    let start = Instant::now();
    let mut talking = JoinSet::new();
    for (i, mut person) in std::mem::take(&mut crowd.people).into_iter().enumerate() {
        talking.spawn(async move {
            let mut heard = Vec::new();
            let mut last = 0;
            let mut swapped = 0;
            let mut said = 0;
            // They all begin within a second, and go on every second.
            let mut next = start + Duration::from_micros((i * 1_000_000 / size) as u64);
            while heard.len() < size * EACH {
                tokio::select! {
                    () = sleep(next.saturating_duration_since(Instant::now())), if said < EACH => {
                        let body = start.elapsed().as_micros().to_string();
                        let (attachments, reply_to) = (Vec::new(), None);
                        person.send(ClientMsg::SendMessage { target, body, attachments, reply_to }).await;
                        said += 1;
                        next += Duration::from_secs(1);
                    }
                    frame = person.frame() => match frame.msg {
                        ServerMsg::Message { msg } => {
                            let sent: u32 = msg.body.parse().unwrap();
                            heard.push(start.elapsed().as_micros() as u32 - sent);
                            swapped += usize::from(msg.id < last);
                            last = msg.id;
                        }
                        ServerMsg::Error { detail, .. } => panic!("{detail}"),
                        _ => {}
                    }
                }
            }
            (person, heard, swapped)
        });
    }
    let all = timeout(PATIENCE, talking.join_all())
        .await
        .expect("everything is heard");
    let elapsed = start.elapsed();
    let work = server_work() - work;
    let swapped: usize = all.iter().map(|a| a.2).sum();
    let mut delays = Vec::new();
    for (person, heard, _) in all {
        assert_eq!(heard.len(), size * EACH, "nothing twice");
        delays.extend(heard);
        crowd.people.push(person);
    }
    let delays = Delays::new(delays);
    delays.say(&format!(
        "{} messages à {size} en {elapsed:.1?}, {swapped} dans le désordre, {work:.2} s de travail",
        size * EACH
    ));
    assert!(delays.part(990) < 1000.0, "soon enough to talk");
    crowd.end().await;
}

/// Thousands of people are rarely all in the same place.
#[tokio::test(flavor = "multi_thread")]
async fn everyone_talks_to_someone() {
    const EACH: usize = 5;
    let size = crowd_size(60) / 2 * 2;
    let mut crowd = Crowd::arrive(size).await;
    let work = server_work();
    let start = Instant::now();
    let mut talking = JoinSet::new();
    let mut people = std::mem::take(&mut crowd.people).into_iter();
    let mut pair = 0;
    while let (Some(mut one), Some(mut other)) = (people.next(), people.next()) {
        // They all begin within a second.
        let turn = Duration::from_micros((pair * 2_000_000 / size) as u64);
        pair += 1;
        talking.spawn(async move {
            sleep(turn).await;
            let user = other.id;
            let ServerMsg::DmOpened { dm } = one.ask(ClientMsg::OpenDm { user }).await else {
                panic!("a conversation");
            };
            let target = MessageTarget::Dm(dm.id);
            let mut heard = Vec::new();
            // Each in turn, every second.
            let mut clock = tokio::time::interval(Duration::from_millis(500));
            for _ in 0..2 * EACH {
                clock.tick().await;
                let body = start.elapsed().as_micros().to_string();
                let (attachments, reply_to) = (Vec::new(), None);
                one.send(ClientMsg::SendMessage {
                    target,
                    body,
                    attachments,
                    reply_to,
                })
                .await;
                let sent: u32 = loop {
                    let frame = other.frame().await;
                    match frame.msg {
                        ServerMsg::Error { detail, .. } => panic!("{detail}"),
                        // Not the answer to its own.
                        ServerMsg::Message { msg } if frame.re.is_none() => {
                            break msg.body.parse().unwrap()
                        }
                        _ => {}
                    }
                };
                heard.push(start.elapsed().as_micros() as u32 - sent);
                std::mem::swap(&mut one, &mut other);
            }
            ([one, other], heard)
        });
    }
    let all = timeout(PATIENCE, talking.join_all())
        .await
        .expect("everything is heard");
    let elapsed = start.elapsed();
    let work = server_work() - work;
    let mut delays = Vec::new();
    for (pair, heard) in all {
        delays.extend(heard);
        crowd.people.extend(pair);
    }
    let delays = Delays::new(delays);
    delays.say(&format!(
        "{size} personnes deux par deux en {elapsed:.1?}, {work:.2} s de travail"
    ));
    assert_eq!(delays.0.len(), size * EACH);
    assert!(delays.part(990) < 1000.0, "soon enough to talk");
    crowd.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_call() {
    const VOICES: usize = 5;
    const TIME: Duration = Duration::from_secs(3);
    /// Every 20 ms.
    const PACE: Duration = Duration::from_millis(20);
    let size = crowd_size(50).min(50);
    let mut crowd = Crowd::gather(size).await;
    let target = crowd.channel(ChannelKind::Voice).await;
    let speaker = crowd.people[0].id;
    for person in &mut crowd.people {
        person.ask(ClientMsg::JoinVoice { target }).await;
    }
    let (source, on) = (VideoSource::Screen, true);
    crowd.people[0]
        .ask(ClientMsg::SetVideo { source, on })
        .await;
    for person in &mut crowd.people[1..] {
        let user = speaker;
        person.ask(ClientMsg::WatchVideo { user, source, on }).await;
    }

    let start = Instant::now();
    let mut calling = JoinSet::new();
    let ticks = TIME.as_millis() / PACE.as_millis();
    for (i, mut person) in std::mem::take(&mut crowd.people).into_iter().enumerate() {
        calling.spawn(async move {
            let conn = person.conn.clone();
            let speaks = i < VOICES;
            let shows = i == 0;
            let mut film = Cutter::new(MediaStream::Screen, 1);
            let mut clock = tokio::time::interval(PACE);
            let (mut sent, mut film_sent) = (0u16, 0);
            let (mut delays, mut film_heard) = (Vec::new(), 0);
            // Long enough for the last packets to arrive.
            let end = tokio::time::sleep(TIME + Duration::from_millis(700));
            tokio::pin!(end);
            loop {
                tokio::select! {
                    () = &mut end => break,
                    _ = clock.tick(), if speaks && u128::from(sent) < ticks => {
                        let mut voice = start.elapsed().as_micros().to_le_bytes().to_vec();
                        voice.resize(80, 0);
                        let packet = MediaPacket::audio(sent, u32::from(sent) * 960, sent == 0, voice);
                        conn.send_datagram(packet.encode().into()).unwrap();
                        // 15 pictures a second, of 16 KB: 2 Mbit/s.
                        if shows && sent % 3 == 0 {
                            let key = sent % 60 == 0;
                            let picture = Coded { data: vec![7; 16_000], key };
                            for (_, packet) in film.cut(&picture, u32::from(sent) * 1800) {
                                conn.send_datagram(packet.into()).unwrap();
                                film_sent += 1;
                            }
                        }
                        sent += 1;
                    }
                    got = conn.recv_datagram() => {
                        let got = got.unwrap();
                        let (_, packet) = split_sender(&got).unwrap();
                        let packet = MediaPacket::decode(packet).unwrap();
                        if packet.stream == MediaStream::Audio {
                            let then = u128::from_le_bytes(packet.payload[..16].try_into().unwrap());
                            delays.push((start.elapsed().as_micros() - then) as u32);
                        } else {
                            film_heard += 1;
                        }
                    }
                    // Requests for a picture, and news of the others.
                    _ = person.frame() => {}
                }
            }
            (person, delays, film_sent, film_heard)
        });
    }
    let all = timeout(PATIENCE, calling.join_all()).await.expect("an end");
    let mut delays = Vec::new();
    let (mut film_sent, mut film_heard) = (0, 0);
    for (person, d, sent, heard) in all {
        delays.extend(d);
        film_sent += sent;
        film_heard += heard;
        crowd.people.push(person);
    }
    let expected = VOICES * (size - 1) * ticks as usize;
    let wanted = film_sent * (size - 1);
    let delays = Delays::new(delays);
    delays.say(&format!(
        "appel à {size}, {expected} paquets de voix attendus"
    ));
    println!("écran partagé : {film_heard} paquets reçus sur {wanted}");
    assert!(delays.0.len() * 100 >= expected * 98, "voices get through");
    assert!(delays.part(990) < 150.0, "soon enough to answer");
    assert!(film_heard * 100 >= wanted * 90, "and the film as well");
    crowd.end().await;
}
