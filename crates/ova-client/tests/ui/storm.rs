//! Everything changes at once while devices come and go: in the end, they all know the
//! same as one just started, which is how things are.
//!
//! What is said depends on `OVA_STORM`, a number; when it is heard, on the machine.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ova_client::model::Model;
use ova_client::remote::{NetEvent, Remote};
use ova_proto::{
    ChannelId, ChannelKind, ClientMsg, DmId, MessageId, MessageTarget, Permissions, RoleId,
    ServerId, ServerMsg, UserId,
};
use ova_server::limits::{Buckets, Limits};
use ova_server::Settings;
use ova_term::Size;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};

use crate::people::{Person, TestServer, SOON};

/// What each person does.
const DEEDS: usize = 250;

/// Devices that arrive in the middle of it.
const DEVICES: usize = 6;

/// Numbers that look drawn, and are the same each time.
pub struct Dice(pub u64);

impl Dice {
    pub fn throw(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % sides as u64) as usize
    }

    pub fn pick<T: Copy>(&mut self, among: &[T]) -> Option<T> {
        (!among.is_empty()).then(|| among[self.throw(among.len())])
    }
}

/// Where it all happens.
struct Scene {
    alice: UserId,
    bob: UserId,
    everyone: Vec<UserId>,
    guild: ServerId,
    code: String,
    role: RoleId,
    /// A group whose name changes.
    crew: DmId,
    /// A group people leave and come back to.
    club: DmId,
    /// Voice channels and conversations where calls are held.
    calls: Vec<MessageTarget>,
    /// Channels that come and go.
    passing: Mutex<Vec<ChannelId>>,
}

/// Someone who never stops.
struct Restless {
    remote: Remote,
    hearing: JoinHandle<()>,
    id: UserId,
    dice: Dice,
    places: Vec<MessageTarget>,
    said: Vec<MessageId>,
}

impl Restless {
    async fn arrive(server: &TestServer, id: UserId, seed: u64) -> Self {
        let (tx, mut events) = mpsc::channel(256);
        let pin = server.identity.fingerprint();
        let token = Some(server.session(id).await);
        let remote = Remote::start(server.addr.clone(), pin, token, tx).unwrap();
        while !matches!(
            timeout(SOON, events.recv()).await.unwrap(),
            Some(NetEvent::Connected { sync: Some(_), .. })
        ) {}
        Self {
            remote,
            hearing: tokio::spawn(async move { while events.recv().await.is_some() {} }),
            id,
            dice: Dice(seed.wrapping_mul(1000) + id),
            places: Vec::new(),
            said: Vec::new(),
        }
    }

    /// Ask, whatever becomes of it: the server may be away, or say no.
    async fn ask(&self, msg: ClientMsg) -> Option<ServerMsg> {
        match self.remote.request(msg).await {
            Ok(answer) => Some(answer),
            Err(_) => {
                while self.remote.request(ClientMsg::Ping).await.is_err() {
                    sleep(Duration::from_millis(5)).await;
                }
                None
            }
        }
    }

    async fn act(&mut self, scene: &Scene) {
        let what = self.dice.throw(30);
        let owner = self.id == scene.bob;
        let msg = match what {
            0..=6 => {
                let Some(target) = self.dice.pick(&self.places) else {
                    return;
                };
                let body = match self.dice.throw(6) {
                    0 => "@alice, viens voir".to_string(),
                    _ => format!("message {} de {}", self.said.len(), self.id),
                };
                ClientMsg::SendMessage {
                    target,
                    body,
                    attachments: Vec::new(),
                    reply_to: None,
                }
            }
            7..=8 => {
                let Some(message) = self.dice.pick(&self.said) else {
                    return;
                };
                let body = format!("corrigé {}", self.dice.throw(1000));
                ClientMsg::EditMessage { message, body }
            }
            9..=10 if !self.said.is_empty() => {
                // The latest too, that nobody may have read yet.
                let from = self.said.len().saturating_sub(4);
                let i = match self.dice.throw(2) {
                    0 => from + self.dice.throw(self.said.len() - from),
                    _ => self.dice.throw(self.said.len()),
                };
                let message = self.said.remove(i);
                ClientMsg::DeleteMessage { message }
            }
            11..=13 => {
                let Some(target) = self.dice.pick(&scene.calls) else {
                    return;
                };
                ClientMsg::JoinVoice { target }
            }
            14 => ClientMsg::LeaveVoice,
            15 => ClientMsg::SetMute {
                muted: self.dice.throw(2) == 0,
            },
            16 => ClientMsg::UpdateProfile {
                display_name: format!("Nom {}", self.dice.throw(1000)),
            },
            17 => ClientMsg::SetNickname {
                server: scene.guild,
                member: self.id,
                nickname: match self.dice.throw(3) {
                    0 => None,
                    n => Some(format!("Surnom {n}")),
                },
            },
            18 if !owner => ClientMsg::LeaveServer {
                server: scene.guild,
            },
            18 | 28 if owner => ClientMsg::KickMember {
                server: scene.guild,
                member: scene.everyone[self.dice.throw(scene.everyone.len())],
            },
            19 | 28 | 29 => ClientMsg::JoinInvite {
                code: scene.code.clone(),
            },
            20 if owner => ClientMsg::CreateChannel {
                server: scene.guild,
                kind: ChannelKind::Text,
                name: format!("passage-{}", self.dice.throw(1000)),
                topic: String::new(),
            },
            21 if owner => {
                let known = scene.passing.lock().unwrap().pop();
                let Some(channel) = known else {
                    return;
                };
                ClientMsg::DeleteChannel { channel }
            }
            22..=23 if owner => {
                let (server, member, role) = (scene.guild, scene.alice, scene.role);
                match self.dice.throw(2) {
                    0 => ClientMsg::AssignRole {
                        server,
                        member,
                        role,
                    },
                    _ => ClientMsg::UnassignRole {
                        server,
                        member,
                        role,
                    },
                }
            }
            24 => ClientMsg::RenameGroup {
                dm: scene.crew,
                name: Some(format!("Équipage {}", self.dice.throw(1000))),
            },
            25 if !owner => ClientMsg::LeaveGroup { dm: scene.club },
            26..=27 => ClientMsg::AddToGroup {
                dm: scene.club,
                user: scene.everyone[self.dice.throw(scene.everyone.len())],
            },
            _ => ClientMsg::Ping,
        };
        match self.ask(msg).await {
            Some(ServerMsg::Message { msg }) => {
                self.said.push(msg.id);
                if self.id == scene.alice && self.dice.throw(2) == 0 {
                    // Reading on one device while others are looking.
                    let (target, up_to) = (msg.target, msg.id);
                    self.ask(ClientMsg::MarkRead { target, up_to }).await;
                }
            }
            Some(ServerMsg::ChannelCreated { channel }) => {
                scene.passing.lock().unwrap().push(channel.id);
            }
            _ => {}
        }
    }
}

/// Everywhere the user can read.
fn conversations(known: &Model) -> Vec<MessageTarget> {
    let channels = known.channel_servers.keys().copied();
    channels
        .map(MessageTarget::Channel)
        .chain(known.dms.iter().map(|d| MessageTarget::Dm(d.id)))
        .collect()
}

/// What differs between two devices of the same person. `opened` says whether they have
/// all opened every conversation.
fn differences(known: &Model, truth: &Model, opened: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut same = |what: &str, a: String, b: String| {
        if a != b {
            out.push(format!("{what}\n    su : {a}\n    vrai : {b}"));
        }
    };
    same("soi", format!("{:?}", known.me), format!("{:?}", truth.me));
    let servers = |m: &Model| -> Vec<String> {
        let one = |g: &ova_client::model::Guild| {
            let d = g.details.as_ref().map(|d| {
                let rights: BTreeSet<String> = d
                    .channel_permissions
                    .iter()
                    .map(|(c, p)| format!("{c} {p:?}"))
                    .collect();
                format!(
                    "{:?} {rights:?} {:?} {:?} {:?} {:?}",
                    d.channels,
                    d.permissions,
                    d.roles,
                    d.members,
                    m.ordered_members(g.summary.id)
                )
            });
            format!("{:?} {d:?}", g.summary)
        };
        m.guilds.iter().map(one).collect()
    };
    same(
        "serveurs",
        format!("{:#?}", servers(known)),
        format!("{:#?}", servers(truth)),
    );
    let dms = |m: &Model| -> BTreeSet<String> {
        let one = |d: &ova_proto::DmSummary| format!("{} {:?} {:?}", d.id, d.name, d.participants);
        m.dms.iter().map(one).collect()
    };
    same(
        "conversations",
        format!("{:?}", dms(known)),
        format!("{:?}", dms(truth)),
    );
    same(
        "appels",
        format!("{:?}", known.calls),
        format!("{:?}", truth.calls),
    );
    for (id, user) in &truth.users {
        same(
            &format!("présence de {id}"),
            known.online.contains(id).to_string(),
            truth.online.contains(id).to_string(),
        );
        if let Some(known) = known.users.get(id) {
            same("profil", format!("{known:?}"), format!("{user:?}"));
        }
    }
    for target in conversations(truth) {
        let read = |m: &Model| {
            let (unread, mentions) = m.unread(target);
            format!(
                "{unread}, dont {mentions} pour soi, après {}",
                m.last_read(target)
            )
        };
        same(&format!("non lus de {target:?}"), read(known), read(truth));
        if !opened {
            continue;
        }
        let from = |m: &Model| {
            m.chats
                .get(&target)
                .and_then(|c| c.messages.first())
                .map(|m| m.id)
        };
        let from = from(known).max(from(truth)).unwrap_or(0);
        let said = |m: &Model| -> String {
            let Some(chat) = m.chats.get(&target).filter(|c| c.loaded && !c.stale) else {
                return "rien".into();
            };
            let after = chat.messages.iter().filter(|m| m.id >= from);
            let said: Vec<String> = after.map(|m| format!("{} {}", m.id, m.body)).collect();
            format!("{said:?}")
        };
        same(&format!("messages de {target:?}"), said(known), said(truth));
    }
    out
}

/// Let everyone take in what arrives until they all know the same.
async fn agree(devices: &mut [Person], fresh: &mut Person, seed: u64, opened: bool) {
    let end = Instant::now() + SOON;
    loop {
        sleep(Duration::from_millis(20)).await;
        fresh.take_in();
        let mut waiting = fresh.app.is_waiting();
        let mut wrong = Vec::new();
        for (i, device) in devices.iter_mut().enumerate() {
            device.take_in();
            waiting |= device.app.is_waiting();
            let all = differences(device.app.known(), fresh.app.known(), opened);
            wrong.extend(all.into_iter().map(|d| format!("appareil {i}, {d}")));
        }
        if wrong.is_empty() && !waiting {
            return;
        }
        assert!(
            Instant::now() < end,
            "OVA_STORM={seed} : {} différences\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }
}

/// Go through all conversations.
async fn see_everything(device: &mut Person) {
    let all = device.app.known().dms.len() + device.app.known().channel_servers.len();
    for _ in 0..all + 1 {
        // Escape leads to the latest messages.
        device.press("alt+down esc");
        device.calm().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_that_arrive_in_the_middle_of_everything_know_the_same_in_the_end() {
    let seed = std::env::var("OVA_STORM").ok();
    let seed: u64 = seed.and_then(|s| s.parse().ok()).unwrap_or(1);
    let plenty = || Buckets::new(1_000_000, Duration::from_millis(1));
    let mut server = TestServer::with_limits(
        Settings {
            require_email: false,
            ..Settings::default()
        },
        Limits {
            messages: plenty(),
            searches: plenty(),
            invites: plenty(),
            calls: plenty(),
            signals: plenty(),
            readings: plenty(),
            ..Limits::default()
        },
    );
    let mut people = Vec::new();
    for (i, name) in ["alice", "bob", "chloe", "david"].iter().enumerate() {
        let id = server.account(name).await;
        people.push(Restless::arrive(&server, id, seed + i as u64).await);
    }
    let alice = people[0].id;
    let everyone: Vec<UserId> = people.iter().map(|p| p.id).collect();

    // Bob has a server, where everyone comes; a group; and each writes to Alice.
    let bob = &people[1];
    let name = "Tempête".to_string();
    let Some(ServerMsg::ServerCreated { server: guild }) =
        bob.ask(ClientMsg::CreateServer { name }).await
    else {
        panic!("a server");
    };
    let guild = guild.id;
    let invite = ClientMsg::CreateInvite {
        server: guild,
        expires_in_secs: None,
        max_uses: None,
    };
    let Some(ServerMsg::InviteCreated { code, .. }) = bob.ask(invite).await else {
        panic!("an invitation");
    };
    let role = ClientMsg::CreateRole {
        server: guild,
        name: "Vigie".into(),
        color: 0xff_80_00,
        permissions: Permissions::default_everyone(),
    };
    let Some(ServerMsg::RoleCreated { role }) = bob.ask(role).await else {
        panic!("a role");
    };
    let voice = ClientMsg::CreateChannel {
        server: guild,
        kind: ChannelKind::Voice,
        name: "Cabine".into(),
        topic: String::new(),
    };
    let Some(ServerMsg::ChannelCreated { channel: voice }) = bob.ask(voice).await else {
        panic!("a voice channel");
    };
    let Some(ServerMsg::ServerState { state }) =
        bob.ask(ClientMsg::OpenServer { server: guild }).await
    else {
        panic!("its description");
    };
    let channels: Vec<MessageTarget> = state
        .channels
        .iter()
        .map(|c| MessageTarget::Channel(c.id))
        .collect();
    let mut groups = Vec::new();
    for name in ["Équipage", "Club"] {
        let group = ClientMsg::CreateGroup {
            name: Some(name.into()),
            members: everyone.clone(),
        };
        let Some(ServerMsg::DmOpened { dm }) = bob.ask(group).await else {
            panic!("a group");
        };
        groups.push(dm.id);
    }
    let (crew, club) = (groups[0], groups[1]);
    let bob = bob.id;
    let calls = vec![MessageTarget::Channel(voice.id), MessageTarget::Dm(crew)];
    for person in &mut people {
        let code = code.clone();
        person.ask(ClientMsg::JoinInvite { code }).await;
        person.places.extend(&channels);
        person
            .places
            .extend(groups.iter().map(|g| MessageTarget::Dm(*g)));
        if person.id != alice {
            let opened = person.ask(ClientMsg::OpenDm { user: alice }).await;
            let Some(ServerMsg::DmOpened { dm }) = opened else {
                panic!("a conversation");
            };
            person.places.push(MessageTarget::Dm(dm.id));
        }
    }
    let personal: Vec<MessageTarget> = people
        .iter()
        .filter_map(|p| p.places.last().copied())
        .collect();
    people[0].places.extend(&personal[1..]);
    let scene = Arc::new(Scene {
        alice,
        bob,
        everyone,
        guild,
        code,
        role: role.id,
        crew,
        club,
        calls,
        passing: Mutex::default(),
    });

    let mut storm = JoinSet::new();
    for mut person in people {
        let scene = scene.clone();
        storm.spawn(async move {
            for _ in 0..DEEDS {
                person.act(&scene).await;
                if person.dice.throw(4) == 0 {
                    let pause = person.dice.throw(8) as u64;
                    sleep(Duration::from_millis(pause)).await;
                }
            }
            person
        });
    }

    let mut dice = Dice(seed);
    let mut devices: Vec<Person> = Vec::new();
    let mut quiet = Vec::new();
    let mut turns = 0;
    while quiet.len() < 4 {
        turns += 1;
        if turns == 60 {
            server.stop().await;
            sleep(Duration::from_millis(30)).await;
            server.resume();
        }
        if devices.len() < DEVICES && dice.throw(12) == 0 {
            let last = dice.pick(&personal);
            let size = Size::new(60 + 10 * devices.len() as u16, 24);
            devices.push(server.device(alice, size, last).await);
        }
        for device in &mut devices {
            device.take_in();
            if device.app.known().me.is_none() {
                continue; // Escape would give up connecting
            }
            match dice.throw(40) {
                0..=2 => device.press("alt+down"),
                3 => device.press("alt+up"),
                4 => device.press("ctrl+n"),
                5..=6 => device.press("pageup"),
                7 => device.press("esc"),
                8 => device.look(false),
                9..=10 => device.look(true),
                11 => device.press("ctrl+z"),
                12 => device.press("ctrl+q"),
                13 => device.press("ctrl+s"),
                14 => device.press("ctrl+d"),
                _ => {}
            }
        }
        sleep(Duration::from_millis(4)).await;
        while let Some(done) = storm.try_join_next() {
            quiet.push(done.unwrap());
        }
    }
    quiet.sort_by_key(|p| p.id);
    let code = scene.code.clone();
    quiet[0].ask(ClientMsg::JoinInvite { code }).await;
    // Two stay, one of whom goes on with their call; two go.
    for gone in quiet.drain(2..) {
        gone.remote.close().await;
        gone.hearing.abort();
    }
    for device in &mut devices {
        device.look(false);
    }

    // One that comes when all is over knows how things are.
    let mut fresh = server.device(alice, Size::new(100, 30), None).await;
    fresh.look(false);
    fresh.until("tout", |_| true).await;
    agree(&mut devices, &mut fresh, seed, false).await;
    see_everything(&mut fresh).await;
    for device in &mut devices {
        see_everything(device).await;
    }
    agree(&mut devices, &mut fresh, seed, true).await;
    // Once all is seen, nothing is said to be new.
    fresh.look(true);
    see_everything(&mut fresh).await;
    agree(&mut devices, &mut fresh, seed, true).await;
    let known = fresh.app.known();
    for target in conversations(known) {
        assert_eq!(known.unread(target), (0, 0), "OVA_STORM={seed} {target:?}");
    }
}
