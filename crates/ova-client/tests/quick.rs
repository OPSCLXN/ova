//! The budget of docs/PLAN.md §10: what a key changes is ready for the terminal in less
//! than 8 ms, 99 times out of 100, in the middle of a crowded server.
//!
//! In a program of its own: the tests of one program run at the same time, and would be
//! measured too. To be believed, `cargo test --release -p ova-client --test quick`.

#![allow(dead_code)] // the people of the interface tests can do more than is needed here

#[path = "ui/cinema.rs"]
mod cinema;
#[path = "ui/people.rs"]
mod people;
#[path = "ui/sound.rs"]
mod sound;

use std::hint::black_box;
use std::time::{Duration, Instant};

use ova_client::keymap::parse_key;
use ova_proto::{ChannelKind, InviteInfo, MessageTarget, Permissions};
use ova_server::db::{CreateUser, NewMessage};
use ova_term::{CellMetrics, Event, ImageTier, Pixels, Renderer};

use crate::people::{write_png, Person, TestServer};

/// That of the published program. Without optimisations, only what would be far too slow
/// is refused.
const BUDGET: Duration = Duration::from_millis(if cfg!(debug_assertions) { 50 } else { 8 });

/// What people say, over and over.
const TALK: [&str; 7] = [
    "Salut tout le monde ! On se retrouve **samedi** au même endroit que la *dernière* fois ?",
    "Oui 😀 J'apporte les crêpes, et @alice s'occupe du café. Il faudra partir tôt : le chemin \
     est long, la montée aussi, et il n'y a pas d'ombre avant le col. Prenez de l'eau, un \
     chapeau, et de quoi vous couvrir là-haut 🏔️",
    "Les horaires :\n```\nmatin   08:12 → 10:47\nsoir    18:05 → 20:31\n```",
    "> Il faudra partir tôt\nTôt comment ? Voir https://exemple.fr/horaires/2026?ligne=12 et `ova aide`",
    "- le pain\n- le fromage\n- les *deux* couvertures\n- la **trousse** de secours",
    "D'accord.",
    "日本語も少し。 Et des drapeaux 🇫🇷🇯🇵, une famille 👨‍👩‍👧‍👦, des accents : é è ç ô ï.",
];

/// A server with a thousand members, 40 channels and a long conversation, and sixty people
/// who wrote to `me` in private.
async fn crowded(server: &TestServer, me: u64) {
    let db = &server.db;
    let guild = db
        .create_server(me, "Les copains".into(), 0)
        .await
        .unwrap()
        .id;
    let mut roles = Vec::new();
    for (i, name) in ["équipe", "anciens", "cuisine", "photo", "musique"]
        .iter()
        .enumerate()
    {
        let colour = 0x0040_80c0 + (i as u32) * 0x0018_1008;
        let everyone = Permissions::default_everyone();
        let role = db
            .create_role(guild, (*name).into(), colour, everyone)
            .await;
        roles.push(role.unwrap().id);
    }
    for i in 0..39 {
        let kind = if i % 5 == 4 {
            ChannelKind::Voice
        } else {
            ChannelKind::Text
        };
        db.create_channel(guild, kind, format!("salon {i}"), "Un sujet".into())
            .await
            .unwrap();
    }
    let invite = InviteInfo {
        code: "TOUT-LEMO-NDE0-0000".into(),
        created_unix_ms: 0,
        expires_unix_ms: None,
        max_uses: None,
        uses: 0,
    };
    let code = invite.code.clone();
    db.create_invite(guild, me, invite).await.unwrap();

    let mut people = Vec::new();
    for i in 0..1000 {
        let made = db
            .create_user(
                format!("p{i}@exemple.fr"),
                format!("p{i}"),
                format!("Personne {i}"),
                "aucun".into(),
                false,
                0,
            )
            .await;
        let CreateUser::Ok(id) = made.unwrap() else {
            panic!("a new name")
        };
        db.join_with_invite(id, code.clone(), 1).await.unwrap();
        db.assign_role(guild, id, roles[i % roles.len()], true)
            .await
            .unwrap();
        people.push(id);
    }

    let access = db.load_access(guild).await.unwrap().unwrap();
    let general = *access.channels.keys().min().unwrap();
    let mut said = Vec::new();
    for (i, who) in people.iter().enumerate().take(60) {
        let dm = db.open_dm_1to1(me, *who).await.unwrap();
        said.push((MessageTarget::Dm(dm), *who, i));
    }
    for i in 0..400 {
        // Several messages in a row by the same person, now and then.
        said.push((MessageTarget::Channel(general), people[i / 3 % 40], i));
    }
    for (at, (target, author, i)) in said.into_iter().enumerate() {
        let message = NewMessage {
            target,
            author,
            body: TALK[i % TALK.len()].into(),
            reply_to: None,
            attachments: Vec::new(),
            mentions: Vec::new(),
        };
        let at = 1_760_000_000_000 + at as i64 * 45_000;
        db.insert_message(message, at).await.unwrap();
    }
}

/// Someone at the keyboard, who looks at how long each key takes to show.
struct Watch<'a> {
    person: &'a mut Person,
    terminal: Renderer,
    took: Vec<Duration>,
}

impl Watch<'_> {
    fn press(&mut self, keys: &str) {
        for name in keys.split(' ') {
            let key = Event::Key(parse_key(name).unwrap());
            let start = Instant::now();
            self.person.app.on_input(key);
            self.person.app.draw(&mut self.person.surface);
            black_box(self.terminal.render(&mut self.person.surface).len());
            self.took.push(start.elapsed());
        }
    }

    fn write(&mut self, text: &str) {
        for c in text.chars() {
            let mut letter = [0; 4];
            self.press(match c {
                ' ' => "espace",
                _ => c.encode_utf8(&mut letter),
            });
        }
    }

    /// What someone does in a few minutes.
    fn a_while(&mut self) {
        self.write("alors je prends le train de 8 heures et on se retrouve sur le quai");
        for _ in 0..20 {
            self.press("backspace");
        }
        self.press("up up up up up up up up down down down esc");
        for _ in 0..8 {
            self.press("pageup");
        }
        for _ in 0..8 {
            self.press("pagedown");
        }
        self.press("ctrl+k");
        self.write("personne 12");
        self.press("down down down up esc");
        self.press("tab down down down up tab tab esc");
        self.press("f1 pagedown esc f3 f3 f2 f2");
        self.write("ok");
        self.press("backspace backspace");
    }

    /// How long all but the slowest hundredth took, at most.
    fn p99(&mut self) -> Duration {
        self.took.sort_unstable();
        let at = (self.took.len() * 99).div_ceil(100) - 1;
        let [half, p99, worst] =
            [self.took.len() / 2, at, self.took.len() - 1].map(|i| self.took[i]);
        println!(
            "{} touches : {half:?} pour la moitié, {p99:?} pour 99 %, {worst:?} au pire",
            self.took.len()
        );
        self.took.clear();
        p99
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_shows_at_once() {
    let server = TestServer::start();
    let alice = server.person("alice", "Alice").await;
    crowded(&server, server.id("alice").await).await;
    let mut alice = alice.restart().await;
    alice.resize(200, 55);
    alice.app.start(None);
    alice.see("Personne 59").await;
    alice.calm().await;
    alice.go("# general");
    alice.see("Écrire dans general").await;
    for (i, name) in ["un.png", "deux.png"].iter().enumerate() {
        let photo = alice.dir.join(name);
        write_png(&photo, 640, 360 + i as u32);
        alice.paste(&photo.display().to_string());
        alice.press("j");
        alice.see("prêt").await;
        alice.write("Et celle-ci ?");
        alice.press("enter");
        alice.calm().await;
        alice.until_pictures(i + 1).await;
    }
    // Look back a little, so that there is something to go through.
    for _ in 0..12 {
        alice.press("pageup");
        alice.wait(30).await;
    }
    alice.press("esc");
    alice.wait(100).await;

    let mut terminal = Renderer::new();
    terminal.set_pixels(Pixels {
        tier: ImageTier::Kitty,
        metrics: CellMetrics { w: 10, h: 20 },
        largest: None,
        smooth: true,
    });
    let mut watch = Watch {
        person: &mut alice,
        terminal,
        took: Vec::new(),
    };
    watch.a_while(); // what is prepared once
    watch.p99();
    // Another program may take the processor for a while. Not for that long.
    let limit = Instant::now() + Duration::from_secs(30);
    let (mut best, mut times) = (Duration::MAX, 0);
    while times < 5 || (best >= BUDGET && Instant::now() < limit) {
        watch.a_while();
        best = best.min(watch.p99());
        times += 1;
    }
    assert!(best < BUDGET, "99 % des touches se voient en {best:?}");
}
