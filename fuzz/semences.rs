//! Writes examples of what is right, for the fuzzers to spoil: `semences <dossier>`.

use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use image::codecs::gif::GifEncoder;
use image::{DynamicImage, Frame, ImageFormat, Rgba, RgbaImage};
use minisign::{KeyAlgorithm, KeyPair};
use ova_fuzz::{Scene, LAST_INVITATION};
use ova_media::video::{Cutter, Encoder, Footage, Pattern};
use ova_media::voice::{sample, VoiceEncoder};
use ova_media::{stamp_sender, MediaPacket, MediaStream};
use ova_proto::frame::encode_to_vec;
use ova_proto::{
    Attachment, ChannelKind, ClientFrame, ClientMsg, FrameKind, MessageTarget, OverrideTarget,
    Permissions, ServerFrame, ServerMsg, VideoSource,
};
use postcard::to_allocvec;

const TEXTS: [&str; 6] = [
    "Salut **Bob**, *ça va* ? @bob :coeur: https://exemple.fr/a?b=c",
    "```rust\nfn main() {}\n```\n> une citation\n~~barré~~ __souligné__ `code`",
    "👩‍👩‍👧‍👦 e\u{301} 日本語 \u{202e}à l'envers\u{202c} \u{200b}",
    "un mot-très-long-sans-aucune-coupure-qui-ne-tient-pas-dans-la-largeur",
    "\t\u{7}\u{1b}[31mrouge\r\n\r\n   ",
    "",
];

const KEYBOARD: [&[u8]; 8] = [
    b"bonjour \xc3\xa9\xf0\x9f\x98\x80\r\t\x7f",
    b"\x1b[A\x1b[1;5B\x1bOP\x1b[15~\x1b[3;2~\x1b[200~coll\xc3\xa9\r\n\x1b[201~",
    b"\x1b[97;5u\x1b[13;2u\x1b[57399;1:3u\x1b[<0;10;5M\x1b[<64;1;1m\x1b[I\x1b[O",
    b"\x1b[?62;4;6;22c\x1b[>1;4000;0c\x1b[?2026;2$y\x1b_Gi=31;OK\x1b\\",
    b"\x1b[6;18;9t\x1b[4;600;800t\x1b[?2;0;1000;1000S\x1bP>|kitty(0.32)\x1b\\",
    b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07\x1b[?997;1n",
    b"\x1b\x1b\x1b[\x1bO\x1b[1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1A",
    b"\xff\xfe\xc3\x28\xe2\x82",
];

/// A day on a server, as everybody asked for it.
fn day() -> Vec<(usize, ClientMsg)> {
    let general = MessageTarget::Channel(1);
    let voice = MessageTarget::Channel(3);
    let dm = MessageTarget::Dm(1);
    let send = |target, body: &str, reply_to| ClientMsg::SendMessage {
        target,
        body: body.into(),
        attachments: Vec::new(),
        reply_to,
    };
    let content = b"une petite note";
    let hash = ova_store::BlobStore::hash_bytes(content).to_string();
    let note = Attachment {
        hash: hash.clone(),
        name: "note.txt".into(),
        mime: "text/plain".into(),
        size: content.len() as u64,
    };
    let everyone = OverrideTarget::Role(1);
    let mut all = vec![
        (0, ClientMsg::Hello),
        (0, ClientMsg::CreateServer { name: "Maison".into() }),
        (0, ClientMsg::CreateChannel { server: 1, kind: ChannelKind::Text, name: "photos".into(), topic: "Vos images".into() }),
        (0, ClientMsg::CreateChannel { server: 1, kind: ChannelKind::Voice, name: "salon".into(), topic: String::new() }),
        (0, ClientMsg::OpenServer { server: 1 }),
        (0, ClientMsg::CreateInvite { server: 1, expires_in_secs: Some(3600), max_uses: Some(5) }),
        (1, ClientMsg::JoinInvite { code: LAST_INVITATION.into() }),
        (2, ClientMsg::JoinInvite { code: LAST_INVITATION.into() }),
        (1, ClientMsg::Sync),
        (0, ClientMsg::Sync),
    ];
    for (i, text) in TEXTS.iter().enumerate() {
        all.push((i % 3, send(general, text, (i > 1).then_some(1))));
    }
    all.extend([
        (0, ClientMsg::AttachOffer { hash: hash.clone(), size: content.len() as u64 }),
        (0, ClientMsg::AttachUpload { hash: hash.clone(), bytes: content.to_vec() }),
        (0, ClientMsg::SendMessage { target: general, body: String::new(), attachments: vec![note], reply_to: None }),
        (1, ClientMsg::AttachFetch { message: 6, hash }),
        (1, ClientMsg::EditMessage { message: 2, body: "corrigé".into() }),
        (0, ClientMsg::DeleteMessage { message: 3 }),
        (1, ClientMsg::History { target: general, before: Some(5), limit: 3 }),
        (1, ClientMsg::MarkRead { target: general, up_to: 4 }),
        (1, ClientMsg::Typing { target: general }),
        (0, ClientMsg::CreateRole { server: 1, name: "Modération".into(), color: 0xff_8800, permissions: Permissions::KICK_MEMBERS.union(Permissions::MANAGE_ROLES) }),
        (0, ClientMsg::UpdateRole { role: 2, name: "Modérateurs".into(), color: 1, permissions: Permissions::BAN_MEMBERS, position: 1 }),
        (0, ClientMsg::AssignRole { server: 1, member: 2, role: 2 }),
        (0, ClientMsg::SetNickname { server: 1, member: 2, nickname: Some("Bobby".into()) }),
        (0, ClientMsg::SetChannelPermissions { channel: 2, target: everyone, allow: Permissions::empty(), deny: Permissions::SEND_MESSAGES }),
        (0, ClientMsg::ListChannelPermissions { channel: 2 }),
        (0, ClientMsg::ClearChannelPermissions { channel: 2, target: everyone }),
        (0, ClientMsg::UpdateChannel { channel: 2, name: "images".into(), topic: String::new(), position: 0 }),
        (0, ClientMsg::JoinVoice { target: voice }),
        (1, ClientMsg::JoinVoice { target: voice }),
        (0, ClientMsg::SetMute { muted: true }),
        (0, ClientMsg::SetVideo { source: VideoSource::Screen, on: true }),
        (1, ClientMsg::WatchVideo { user: 1, source: VideoSource::Screen, on: true }),
        (1, ClientMsg::RequestKeyframe { user: 1, source: VideoSource::Screen }),
        (1, ClientMsg::ResendVideo { user: 1, source: VideoSource::Screen, packets: vec![1, 2, 3] }),
        (1, ClientMsg::LeaveVoice),
        (1, ClientMsg::BanMember { server: 1, member: 3, reason: "essai".into() }),
        (1, ClientMsg::ListBans { server: 1 }),
        (0, ClientMsg::UnbanMember { server: 1, user: 3 }),
        (0, ClientMsg::ListInvites { server: 1 }),
        (0, ClientMsg::SearchUser { handle: "bob".into() }),
        (0, ClientMsg::OpenDm { user: 2 }),
        (0, send(dm, "salut", None)),
        (1, ClientMsg::JoinVoice { target: dm }),
        (0, ClientMsg::CreateGroup { name: Some("Trio".into()), members: vec![2, 3] }),
        (0, ClientMsg::RenameGroup { dm: 2, name: None }),
        (2, ClientMsg::LeaveGroup { dm: 2 }),
        (0, ClientMsg::ListSessions),
        (0, ClientMsg::UpdateProfile { display_name: "Alice M.".into() }),
        (0, ClientMsg::KickMember { server: 1, member: 2 }),
        (0, ClientMsg::TransferServer { server: 1, to: 2 }),
        (0, ClientMsg::DeleteChannel { channel: 1 }),
        (0, ClientMsg::DeleteRole { role: 2 }),
        (0, ClientMsg::DeleteServer { server: 1 }),
        (0, ClientMsg::Logout),
    ]);
    all
}

/// A picture, in every format that is shown, and one that moves.
fn pictures() -> Vec<(&'static str, Vec<u8>)> {
    let picture = |turn: u32| {
        RgbaImage::from_fn(48, 32, |x, y| {
            Rgba([(x * 5) as u8, (y * 7) as u8, (x * y + turn * 60) as u8, 255 - (x + y) as u8])
        })
    };
    let clear = DynamicImage::ImageRgba8(picture(0));
    let plain = DynamicImage::ImageRgb8(clear.to_rgb8());
    let encode = |picture: &DynamicImage, format| {
        let mut out = Cursor::new(Vec::new());
        picture.write_to(&mut out, format).unwrap();
        out.into_inner()
    };
    let mut moving = Vec::new();
    let mut encoder = GifEncoder::new(&mut moving);
    encoder.encode_frames((0..3).map(|turn| Frame::new(picture(turn)))).unwrap();
    drop(encoder);
    vec![
        ("clair.png", encode(&clear, ImageFormat::Png)),
        ("plein.png", encode(&plain, ImageFormat::Png)),
        ("gris.png", encode(&DynamicImage::ImageLuma8(clear.to_luma8()), ImageFormat::Png)),
        ("photo.jpg", encode(&plain, ImageFormat::Jpeg)),
        ("clair.webp", encode(&clear, ImageFormat::WebP)),
        ("plein.bmp", encode(&plain, ImageFormat::Bmp)),
        ("bouge.gif", moving),
    ]
}

fn datagram(out: &mut Vec<u8>, packet: &[u8]) {
    let whole = stamp_sender(2, packet);
    out.extend(u16::try_from(whole.len()).unwrap().to_le_bytes());
    out.push(20);
    out.extend(whole);
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let folder = std::env::args().nth(1).expect("semences <dossier>");
    let folder = Path::new(&folder);
    let write = |target: &str, name: &str, data: &[u8]| {
        fs::create_dir_all(folder.join(target)).unwrap();
        fs::write(folder.join(target).join(name), data).unwrap();
    };

    for (i, keys) in KEYBOARD.iter().enumerate() {
        write("saisie", &format!("{i}"), &[&[3], *keys].concat());
    }
    for (i, text) in TEXTS.iter().enumerate() {
        write("texte", &format!("{i}"), &[&[40, 9], text.as_bytes()].concat());
    }

    // The day, as asked for, then as Alice saw it.
    let mut scene = Scene::new().await;
    let (mut asked, mut seen, mut arrival) = (Vec::new(), Vec::new(), 0);
    for (i, (who, msg)) in day().into_iter().enumerate() {
        asked.push(who as u8);
        asked.extend(to_allocvec(&msg).unwrap());
        let id = i as u32;
        let frame = to_allocvec(&ClientFrame { id, msg: msg.clone() }).unwrap();
        write("protocole", &format!("demande-{i}"), &frame);
        let framed = encode_to_vec(FrameKind::Control, &frame);
        write("protocole", &format!("trame-{i}"), &[&[7], &framed[..]].concat());
        write("serveur", &format!("{i}"), &asked);
        for (j, (_, msg)) in scene.ask(who, msg).await.swap_remove(0).into_iter().enumerate() {
            let is_sync = matches!(msg, ServerMsg::Synced { .. });
            let bytes = to_allocvec(&msg).unwrap();
            if is_sync {
                // What was told before it is in it.
                seen = bytes;
                arrival = seen.len();
                // Then the keys that open the first conversation: Ctrl+N.
                seen.extend([100 + 24 + 23, 250]);
            } else if !seen.is_empty() {
                // The same, but heard before the state: it may well have been in it.
                let (state, rest) = seen.split_at(arrival);
                let early = [state, &[250], &bytes, rest].concat();
                write("client", &format!("tot-{i}-{j}"), &early);
                seen.push(0);
                seen.extend(bytes);
                seen.push([100, 104, 107, 105, 116][i % 5]);
            }
            let frame = to_allocvec(&ServerFrame { re: Some(id), msg }).unwrap();
            write("protocole", &format!("reponse-{i}-{j}"), &frame);
        }
        if !seen.is_empty() {
            write("client", &format!("{i}"), &seen);
        }
    }
    scene.end().await;

    // A voice, a film, then both.
    let mut voice = Vec::new();
    let mut encoder = VoiceEncoder::new(32_000).unwrap();
    let speech = sample::voice(0.4, 140.0, true);
    for (i, block) in speech.as_chunks().0.iter().enumerate() {
        let payload = encoder.encode(block).unwrap().to_vec();
        let i = i as u16;
        let packet = MediaPacket::audio(i, u32::from(i) * 960, i == 0, payload);
        datagram(&mut voice, &packet.encode());
    }
    let mut film = Vec::new();
    let mut encoder = Encoder::new(Footage::Camera, 200, 15).unwrap();
    let mut cutter = Cutter::new(MediaStream::Camera, 0);
    let mut pattern = Pattern::new(96, 64);
    for i in 0..4u32 {
        let at = Duration::from_millis(u64::from(i) * 66);
        if let Some(coded) = encoder.encode(&pattern.next(), at).unwrap() {
            for (_, packet) in cutter.cut(&coded, i * 5940) {
                datagram(&mut film, &packet);
            }
        }
    }
    write("appel", "voix", &voice);
    write("appel", "film", &film);
    write("appel", "tout", &[voice, film].concat());

    let films = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/ova-media/tests/films");
    for entry in fs::read_dir(films).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if !name.ends_with(".sh") {
            write("fichier", &name, &fs::read(entry.path()).unwrap());
        }
    }

    for (name, picture) in pictures() {
        write("image", name, &picture);
    }

    let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
    let list = format!("# Ova 1.2.3\n{}  ova-linux-x86_64\n{}  ova.exe\n", "ab".repeat(32), "0f".repeat(32));
    let signature = minisign::sign(None, &pair.sk, list.as_bytes(), None, None).unwrap();
    write("versions", "0", format!("{list}\0{}", signature.into_string()).as_bytes());
}
