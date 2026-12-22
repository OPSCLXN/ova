//! End-to-end: the **M5 Definition of Done** — a multi-party voice call over
//! real QUIC loopback, forwarded by the server's SFU, played out through the
//! jitter buffer with bounded latency.
//!
//! Three real `ova-client` sessions authenticate, join one voice channel, and
//! then one of them "speaks": PCM frames are encoded by the voice codec, framed
//! as media packets, and sent as QUIC **datagrams**. The server forwards each
//! datagram to the *other* participants without transcoding. Each listener
//! feeds what it receives into a [`JitterBuffer`], and we assert the audio comes
//! back out in order, intact, and with the buffer's added latency staying well
//! under the 150 ms real-time budget.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ova_auth::SecretKey;
use ova_client::{Session, Transport};
use ova_media::{JitterBuffer, MediaPacket, PassthroughCodec, Playout, VoiceCodec};
use ova_net::{tls, Server};
use ova_proto::{ChannelKind, ClientMsg, ServerMsg, UserId};
use ova_server::{serve, Db, DevMailer, Hub, Mailer, Service};
use ova_store::BlobStore;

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
    let id = tls::self_signed(vec!["localhost".into()]).unwrap();
    let pin = id.pin();
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    let addr = server.local_addr().unwrap();
    let store_dir = std::env::temp_dir().join(format!(
        "ova-m5-store-{}-{}",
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

async fn onboard(t: &Transport, email: &str, handle: &str, pw: &str) -> (Session, UserId) {
    let mut s = t.connect().await.unwrap();
    assert!(matches!(
        s.request(ClientMsg::Register {
            email: email.into(),
            handle: handle.into(),
            display_name: handle.into(),
            password: pw.into(),
        })
        .await
        .unwrap(),
        ServerMsg::Registered { .. }
    ));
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

/// The voice codec used on both ends of the call. Narrowband (8 kHz mono,
/// 20 ms = 160 samples) so one *uncompressed* passthrough frame (320 B + 8 B
/// header) fits in a single QUIC datagram at the conservative initial MTU. The
/// real deployment swaps in Opus (ADR-0028), which compresses a 48 kHz frame to
/// well under the same limit — the pipeline around it is identical.
fn voice_codec() -> PassthroughCodec {
    PassthroughCodec::new(8_000, 1, 160)
}

/// A deterministic 20 ms mono frame whose samples encode `(frame, i)` so a
/// listener can prove it received the right frame in the right order.
fn tone_frame(frame: u16, samples: usize) -> Vec<i16> {
    (0..samples)
        .map(|i| {
            let v = (u32::from(frame) * 131 + i as u32) % 4096;
            v as i16 - 2048
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m5_definition_of_done() {
    let srv = start_server().await;
    let (mut alice, _a) = onboard(
        &srv.transport(),
        "alice@example.com",
        "alice",
        "correct horse",
    )
    .await;
    let (mut bob, _b) = onboard(&srv.transport(), "bob@example.com", "bob", "battery staple").await;
    let (mut carol, _c) = onboard(
        &srv.transport(),
        "carol@example.com",
        "carol",
        "stapler horse",
    )
    .await;

    // Alice builds a server with a voice channel; Bob and Carol join it.
    let server = match alice
        .request(ClientMsg::CreateServer {
            name: "Appel".into(),
        })
        .await
        .unwrap()
    {
        ServerMsg::ServerCreated { server } => server.id,
        other => panic!("create server: {other:?}"),
    };
    let voice_ch = match alice
        .request(ClientMsg::CreateChannel {
            server,
            kind: ChannelKind::Voice,
            name: "vocal".into(),
            topic: String::new(),
        })
        .await
        .unwrap()
    {
        ServerMsg::ChannelCreated { channel } => channel.id,
        other => panic!("create voice channel: {other:?}"),
    };
    let code = match alice
        .request(ClientMsg::CreateInvite { server })
        .await
        .unwrap()
    {
        ServerMsg::InviteCreated { code, .. } => code,
        other => panic!("invite: {other:?}"),
    };
    for (who, s) in [("bob", &mut bob), ("carol", &mut carol)] {
        assert!(
            matches!(
                s.request(ClientMsg::JoinInvite { code: code.clone() })
                    .await
                    .unwrap(),
                ServerMsg::JoinedServer { .. }
            ),
            "{who} joins server"
        );
    }

    // All three join the voice channel; each is told the roster.
    for (who, s) in [
        ("alice", &mut alice),
        ("bob", &mut bob),
        ("carol", &mut carol),
    ] {
        s.send(ClientMsg::JoinVoice { channel: voice_ch })
            .await
            .unwrap();
        let mut skipped = Vec::new();
        let r = s
            .recv_until(
                |m| matches!(m, ServerMsg::VoiceState { channel, .. } if *channel == voice_ch),
                &mut skipped,
            )
            .await;
        assert!(r.is_some(), "{who} sees a VoiceState");
    }
    // Let every JoinVoice register at the SFU before anyone speaks (so the first
    // packets are not dropped for lack of forward targets).
    tokio::time::sleep(Duration::from_millis(100)).await;

    // --- Alice speaks. ----------------------------------------------------
    const FRAMES: u16 = 25; // 25 × 20 ms = half a second of audio
    let mut enc = voice_codec();
    let samples = enc.frame_samples();
    let mut sent = Vec::new();
    for seq in 0..FRAMES {
        let pcm = tone_frame(seq, samples);
        let payload = enc.encode(&pcm).unwrap();
        // RTP-style timestamp: one tick per sample, 160 samples (20 ms) a frame.
        let packet = MediaPacket::audio(seq, u32::from(seq) * samples as u32, false, payload);
        alice.send_datagram(packet.encode()).unwrap();
        sent.push(pcm);
        // Pace like a real encoder so datagrams don't all land in one burst.
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // --- Bob and Carol listen, through their jitter buffers. --------------
    // Each is an independent receiver, proving the SFU fanned the stream out.
    let bob_pcm = drain_voice(&mut bob, FRAMES).await;
    let carol_pcm = drain_voice(&mut carol, FRAMES).await;

    assert_eq!(bob_pcm, sent, "bob hears every frame, in order, intact");
    assert_eq!(carol_pcm, sent, "carol hears the same call");

    // Alice must not hear her own voice looped back.
    assert!(
        tokio::time::timeout(Duration::from_millis(200), alice.recv_datagram())
            .await
            .is_err(),
        "the speaker is never forwarded her own audio"
    );

    alice.close();
    bob.close();
    carol.close();
}

/// Receive up to `frames` audio datagrams, push them through a voice jitter
/// buffer, and return the decoded PCM frames in playout order. Also asserts the
/// buffer's steady-state latency stays within the real-time budget.
async fn drain_voice(s: &mut Session, frames: u16) -> Vec<Vec<i16>> {
    let mut jb = JitterBuffer::for_voice();
    let mut dec = voice_codec();
    let mut out = Vec::new();
    let mut received = 0u16;
    let mut max_depth = 0usize;

    while out.len() < frames as usize {
        // Pull a datagram (with a generous ceiling so a lost tail can't hang).
        let got = tokio::time::timeout(Duration::from_secs(2), s.recv_datagram()).await;
        match got {
            Ok(Ok(bytes)) => {
                let pkt = MediaPacket::decode(&bytes).expect("valid media packet");
                jb.push(pkt);
                received += 1;
                max_depth = max_depth.max(jb.depth());
            }
            _ => break, // timed out or closed: play out whatever we have
        }
        // Drain whatever is playable so far.
        loop {
            match jb.pop() {
                Playout::Packet(p) => out.push(dec.decode(&p.payload).unwrap()),
                Playout::Lost => {} // concealment — none expected on loopback
                Playout::Starved => break,
            }
        }
        if received >= frames {
            break;
        }
    }
    // Flush any still-buffered packets now the stream has ended.
    loop {
        match jb.pop() {
            Playout::Packet(p) => out.push(dec.decode(&p.payload).unwrap()),
            Playout::Lost => {}
            Playout::Starved => break,
        }
    }

    // Bounded latency: the jitter buffer primes at 2 frames and we never let it
    // grow unboundedly. 2 × 20 ms = 40 ms of added latency ≪ 150 ms budget.
    let added_ms = max_depth as u64 * 20;
    assert!(
        added_ms <= 150,
        "jitter latency {added_ms} ms exceeds the 150 ms real-time budget (depth {max_depth})"
    );
    assert_eq!(jb.stats().lost, 0, "no gaps on a loopback call");
    out
}
