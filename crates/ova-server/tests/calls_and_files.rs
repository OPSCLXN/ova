//! Calls and attachments, at the level of requests. The transport of media and
//! file contents is covered by `network.rs`.

mod common;

use common::{quiet, Conn, Harness};
use ova_media::{split_sender, MediaPacket, MediaStream};
use ova_proto::{
    Attachment, CallEnd, ChannelKind, ClientMsg, ErrorCode, MessageTarget, OverrideTarget,
    Permissions as P, ServerId, ServerMsg, VideoSource, MAX_INLINE_ATTACHMENT,
};
use ova_store::BlobStore;

fn join(target: MessageTarget) -> ClientMsg {
    ClientMsg::JoinVoice { target }
}

fn audio() -> Vec<u8> {
    MediaPacket {
        stream: MediaStream::Audio,
        seq: 1,
        timestamp: 0,
        marker: false,
        last: false,
        payload: vec![1; 40],
    }
    .encode()
}

fn heard(c: &mut Conn) -> Vec<u64> {
    std::iter::from_fn(|| c.end.voice.try_recv().ok())
        .map(|d| split_sender(&d).unwrap().0)
        .collect()
}

/// Who is in a call, according to the last thing `c` was told.
fn roster(events: &[ServerMsg], at: MessageTarget) -> Option<Vec<u64>> {
    events.iter().rev().find_map(|e| match e {
        ServerMsg::VoiceState {
            target,
            participants,
        } if *target == at => Some(participants.iter().map(|p| p.user).collect()),
        _ => None,
    })
}

async fn voice_server(h: &Harness) -> (Conn, Conn, Conn, ServerId, MessageTarget) {
    let (mut a, mut b, mut c) = (
        h.user("alice").await,
        h.user("bob").await,
        h.user("carol").await,
    );
    let s = a.new_server("Radio").await;
    a.bring(s, &mut b).await;
    a.bring(s, &mut c).await;
    let room = a.new_channel(s, ChannelKind::Voice, "studio").await.id;
    quiet([&mut a, &mut b, &mut c]);
    (a, b, c, s, MessageTarget::Channel(room))
}

#[tokio::test]
async fn people_write_in_a_voice_channel_too() {
    let h = Harness::new().await;
    let (mut a, mut b, _, _, room) = voice_server(&h).await;
    a.ask(join(room)).await;
    let link = ClientMsg::SendMessage {
        target: room,
        body: "https://exemple.fr".into(),
        attachments: vec![],
        reply_to: None,
    };
    let ServerMsg::Message { msg } = a.ask(link).await else {
        panic!("not sent");
    };
    assert!(b
        .events()
        .contains(&ServerMsg::Message { msg: msg.clone() }));
    // Whoever comes later finds it, not yet read.
    let ServerMsg::Synced { reads, calls, .. } = b.ask(ClientMsg::Sync).await else {
        panic!("no state");
    };
    let read = reads.iter().find(|r| r.target == room).unwrap();
    assert_eq!((read.unread, read.last_read), (1, 0));
    assert_eq!(calls.len(), 1);
}

#[tokio::test]
async fn people_meet_in_a_voice_channel() {
    let h = Harness::new().await;
    let (mut a, mut b, mut c, s, room) = voice_server(&h).await;
    let r = a.ask(join(room)).await;
    assert_eq!(roster(&[r], room), Some(vec![a.id]));
    // Everyone sees who is there without being in it.
    assert_eq!(roster(&c.events(), room), Some(vec![a.id]));
    let r = b.ask(join(room)).await;
    assert_eq!(roster(&[r], room), Some(vec![a.id, b.id]));
    assert_eq!(roster(&a.events(), room), Some(vec![a.id, b.id]));
    assert_eq!(c.open(s).await.calls.len(), 1);

    h.svc.relay_media(a.link.id(), &audio());
    assert_eq!(heard(&mut b), [a.id]);
    assert!(heard(&mut a).is_empty() && heard(&mut c).is_empty());
    a.done(ClientMsg::SetMute { muted: true }).await;
    h.svc.relay_media(a.link.id(), &audio());
    assert!(heard(&mut b).is_empty());

    let gone = a.id;
    a.hang_up().await;
    assert_eq!(roster(&c.events(), room), Some(vec![b.id]));
    let r = b.ask(ClientMsg::LeaveVoice).await;
    let left = ServerMsg::VoiceLeft {
        target: Some(room),
        reason: CallEnd::Left,
    };
    assert_eq!(r, left);
    assert_eq!(roster(&c.events(), room), Some(vec![]));
    assert_ne!(gone, b.id);
    b.refused(ClientMsg::SetMute { muted: true }, ErrorCode::Invalid)
        .await;
}

#[tokio::test]
async fn a_call_in_a_conversation_reaches_the_other_person() {
    let h = Harness::new().await;
    let (mut a, mut b) = (h.user("alice").await, h.user("bob").await);
    let target = MessageTarget::Dm(a.dm(b.id).await);
    a.say(target, "je t'appelle").await;
    quiet([&mut a, &mut b]);
    a.ask(join(target)).await;
    assert_eq!(roster(&b.events(), target), Some(vec![a.id]), "it rings");
    b.ask(join(target)).await;
    h.svc.relay_media(b.link.id(), &audio());
    assert_eq!(heard(&mut a), [b.id]);
    // Someone who connects during the call finds it.
    let mut late = h.device_of(&b).await;
    let ServerMsg::Synced { calls, .. } = late.ask(ClientMsg::Sync).await else {
        panic!();
    };
    assert_eq!(calls.len(), 1);
}

#[tokio::test]
async fn a_call_shows_the_conversation_to_whom_it_reaches() {
    let h = Harness::new().await;
    let (mut a, mut b) = (h.user("alice").await, h.user("bob").await);
    let dm = a.dm(b.id).await;
    let target = MessageTarget::Dm(dm);
    a.ask(join(target)).await;
    let got = b.events();
    let place = |wanted: &dyn Fn(&ServerMsg) -> bool| got.iter().position(wanted);
    let shown = place(&|e| matches!(e, ServerMsg::DmOpened { dm: d } if d.id == dm));
    let rings = place(&|e| matches!(e, ServerMsg::VoiceState { .. }));
    assert!(shown.is_some() && shown < rings, "{got:?}");
    assert_eq!(roster(&got, target), Some(vec![a.id]));
    // It stays there, whether or not Bob answers.
    a.ask(ClientMsg::LeaveVoice).await;
    let ServerMsg::Synced { dms, .. } = b.ask(ClientMsg::Sync).await else {
        panic!();
    };
    assert_eq!(dms.len(), 1);

    // Nobody can make it ring without end.
    for _ in 0..19 {
        a.ask(join(target)).await;
        a.ask(ClientMsg::LeaveVoice).await;
    }
    a.refused(join(target), ErrorCode::RateLimited).await;
}

#[tokio::test]
async fn a_call_follows_the_user_to_their_other_device() {
    let h = Harness::new().await;
    let (mut a, mut b, _c, _s, room) = voice_server(&h).await;
    a.ask(join(room)).await;
    b.ask(join(room)).await;
    let mut phone = h.device_of(&a).await;
    a.events();
    phone.ask(join(room)).await;
    let moved = ServerMsg::VoiceLeft {
        target: Some(room),
        reason: CallEnd::MovedElsewhere,
    };
    assert!(a.events().contains(&moved));
    assert_eq!(roster(&b.events(), room).unwrap().len(), 2, "not twice");
    h.svc.relay_media(b.link.id(), &audio());
    assert_eq!(heard(&mut phone), [b.id]);
    assert!(heard(&mut a).is_empty());
}

#[tokio::test]
async fn permissions_apply_to_calls_in_progress() {
    let h = Harness::new().await;
    let (mut a, mut b, mut c, s, room) = voice_server(&h).await;
    let MessageTarget::Channel(ch) = room else {
        panic!();
    };
    for x in [&mut a, &mut b, &mut c] {
        x.ask(join(room)).await;
    }
    let deny = |member, what| ClientMsg::SetChannelPermissions {
        channel: ch,
        target: OverrideTarget::Member(member),
        allow: P::empty(),
        deny: what,
    };
    // Losing the right to speak silences at once.
    a.done(deny(b.id, P::SPEAK)).await;
    h.svc.relay_media(b.link.id(), &audio());
    assert!(heard(&mut c).is_empty());
    // Losing the right to be there hangs up.
    quiet([&mut a, &mut b, &mut c]);
    let removed = ServerMsg::VoiceLeft {
        target: Some(room),
        reason: CallEnd::Removed,
    };
    a.done(deny(b.id, P::CONNECT)).await;
    assert!(b.events().contains(&removed));
    assert_eq!(roster(&c.events(), room), Some(vec![a.id, c.id]));
    b.refused(join(room), ErrorCode::Forbidden).await;
    // So does being kicked…
    a.done(ClientMsg::KickMember {
        server: s,
        member: c.id,
    })
    .await;
    assert!(c.events().contains(&removed));
    // …and the channel disappearing.
    a.done(ClientMsg::DeleteChannel { channel: ch }).await;
    assert!(a.events().contains(&removed));
    h.svc.relay_media(a.link.id(), &audio());
}

#[tokio::test]
async fn video_is_watched_on_request() {
    let h = Harness::new().await;
    let (mut a, mut b, _c, _s, room) = voice_server(&h).await;
    a.ask(join(room)).await;
    b.ask(join(room)).await;
    let source = VideoSource::Screen;
    let watch = |user, on| ClientMsg::WatchVideo { user, source, on };
    b.refused(watch(a.id, true), ErrorCode::NotFound).await;
    a.done(ClientMsg::SetVideo { source, on: true }).await;
    let events = b.events();
    assert!(events.iter().any(|e| matches!(e,
        ServerMsg::VoiceState { participants, .. } if participants.iter().any(|p| p.screen))));
    a.events();
    b.done(watch(a.id, true)).await;
    assert_eq!(
        a.events(),
        [ServerMsg::KeyframeNeeded { source }],
        "a newcomer needs a complete picture"
    );
    // What got lost on the way here is asked for further up.
    let user = a.id;
    let resend = |packets| ClientMsg::ResendVideo {
        user,
        source,
        packets,
    };
    b.done(resend(vec![5, 6])).await;
    let packets = vec![5, 6];
    assert_eq!(a.events(), [ServerMsg::ResendNeeded { source, packets }]);
    b.refused(resend(vec![0; 65]), ErrorCode::Invalid).await;
    let r = a.ask(ClientMsg::SetVideo { source, on: false }).await;
    assert_eq!(r, ServerMsg::Done);
    b.refused(watch(a.id, true), ErrorCode::NotFound).await;
}

// --- Attachments ---------------------------------------------------------

fn offer(data: &[u8]) -> ClientMsg {
    ClientMsg::AttachOffer {
        hash: BlobStore::hash_bytes(data),
        size: data.len() as u64,
    }
}

fn attached(target: MessageTarget, data: &[u8], name: &str) -> ClientMsg {
    ClientMsg::SendMessage {
        target,
        body: String::new(),
        attachments: vec![Attachment {
            hash: BlobStore::hash_bytes(data),
            name: name.into(),
            mime: "Text/Plain".into(),
            size: 1, // the server knows better
        }],
        reply_to: None,
    }
}

async fn upload(c: &mut Conn, data: &[u8]) {
    let hash = BlobStore::hash_bytes(data);
    let r = c.ask(offer(data)).await;
    assert!(matches!(r, ServerMsg::AttachNeedUpload { .. }), "{r:?}");
    let r = c
        .ask(ClientMsg::AttachUpload {
            hash: hash.clone(),
            bytes: data.to_vec(),
        })
        .await;
    assert_eq!(r, ServerMsg::AttachReady { hash });
}

#[tokio::test]
async fn a_file_travels_once_and_only_to_those_who_may_see_it() {
    let h = Harness::new().await;
    let (mut a, mut b, mut eve) = (
        h.user("alice").await,
        h.user("bob").await,
        h.user("eve").await,
    );
    let target = MessageTarget::Dm(a.dm(b.id).await);
    let data = b"un petit fichier".repeat(20);
    let hash = BlobStore::hash_bytes(&data);
    // Knowing a hash is not having the file.
    a.refused(attached(target, &data, "x"), ErrorCode::NotFound)
        .await;
    upload(&mut a, &data).await;
    let ServerMsg::Message { msg } = a.ask(attached(target, &data, "../notes.txt")).await else {
        panic!();
    };
    let expected = Attachment {
        hash: hash.clone(),
        name: "notes.txt".into(),
        mime: "text/plain".into(),
        size: data.len() as u64,
    };
    assert_eq!(msg.attachments, [expected]);

    let fetch = ClientMsg::AttachFetch {
        message: msg.id,
        hash: hash.clone(),
    };
    let r = b.ask(fetch.clone()).await;
    let ServerMsg::AttachStream { size, ticket, .. } = r else {
        panic!("{r:?}");
    };
    assert_eq!(size, data.len() as u64);
    let download = b.end.downloads.try_recv().unwrap();
    assert_eq!((download.ticket, download.hash), (ticket, hash.clone()));
    eve.refused(fetch, ErrorCode::NotFound).await;

    // Sending the same content again takes a proof instead of an upload…
    let r = b.ask(offer(&data)).await;
    let ServerMsg::AttachChallenge { offset, len, .. } = r else {
        panic!("{r:?}");
    };
    let prove = |window: &[u8]| ClientMsg::AttachProof {
        hash: hash.clone(),
        window: window.to_vec(),
    };
    let (from, to) = (offset as usize, (offset + len) as usize);
    b.refused(prove(&vec![0; len as usize]), ErrorCode::Forbidden)
        .await;
    // …and a failed proof cannot be retried on the same challenge.
    b.refused(prove(&data[from..to]), ErrorCode::Forbidden)
        .await;
    let ServerMsg::AttachChallenge { offset, len, .. } = b.ask(offer(&data)).await else {
        panic!();
    };
    let (from, to) = (offset as usize, (offset + len) as usize);
    let r = b.ask(prove(&data[from..to])).await;
    assert_eq!(r, ServerMsg::AttachReady { hash });
    let r = b.ask(attached(target, &data, "copie.txt")).await;
    assert!(matches!(r, ServerMsg::Message { .. }));
    assert_eq!(h.store.used(), data.len() as u64, "stored once");
}

#[tokio::test]
async fn uploads_are_checked() {
    let h = Harness::with(|s| {
        s.require_email = false;
        s.max_attachment_bytes = 1 << 20;
    })
    .await;
    let mut a = h.user("alice").await;
    let hash = BlobStore::hash_bytes(b"abc");
    let offer = |hash: &str, size| ClientMsg::AttachOffer {
        hash: hash.into(),
        size,
    };
    a.refused(offer(&hash, 0), ErrorCode::Invalid).await;
    a.refused(offer(&hash, (1 << 20) + 1), ErrorCode::TooLarge)
        .await;
    a.refused(offer("../../etc/passwd", 3), ErrorCode::Protocol)
        .await;
    let send = |bytes: &[u8]| ClientMsg::AttachUpload {
        hash: hash.clone(),
        bytes: bytes.to_vec(),
    };
    a.refused(send(b"abc"), ErrorCode::Protocol).await; // never offered
    a.ask(offer(&hash, 3)).await;
    a.refused(send(b"abcd"), ErrorCode::Protocol).await; // not that size
    a.refused(send(b"xyz"), ErrorCode::Protocol).await; // not that content
    assert!(!h.store.exists(&hash));
    let big = vec![0u8; MAX_INLINE_ATTACHMENT + 1];
    a.ask(offer(&BlobStore::hash_bytes(&big), big.len() as u64))
        .await;
    a.refused(
        ClientMsg::AttachUpload {
            hash: BlobStore::hash_bytes(&big),
            bytes: big,
        },
        ErrorCode::Protocol,
    )
    .await;
}

#[tokio::test]
async fn deleted_files_are_forgotten_in_time() {
    let h = Harness::new().await;
    let (mut a, b) = (h.user("alice").await, h.user("bob").await);
    let target = MessageTarget::Dm(a.dm(b.id).await);
    upload(&mut a, b"ephemere").await;
    let ServerMsg::Message { msg } = a.ask(attached(target, b"ephemere", "a")).await else {
        panic!();
    };
    let live = |v: Vec<String>| v.into_iter().collect::<std::collections::HashSet<_>>();
    assert_eq!(h.db.live_blobs().await.unwrap().len(), 1);
    a.ask(ClientMsg::DeleteMessage { message: msg.id }).await;
    h.svc.housekeeping().await;
    let hash = BlobStore::hash_bytes(b"ephemere");
    assert!(h.store.exists(&hash), "recent files are spared");
    let live = live(h.db.live_blobs().await.unwrap());
    assert!(live.is_empty());
    h.store.sweep(&live, std::time::Duration::ZERO).unwrap();
    assert!(!h.store.exists(&hash));
}
