//! What the fuzzers share: three people and their server, without a network.

use std::path::PathBuf;
use std::sync::Arc;

use ova_auth::{token, SecretKey};
use ova_core::panics;
use ova_proto::{ClientFrame, ClientMsg, ErrorCode, ServerMsg};
use ova_server::hub::{Link, LinkEnd};
use ova_server::{ConnState, Db, LogMailer, Service, Settings};
use ova_store::BlobStore;

/// From now on, a panic in a library while it reads what others made is only a damaged
/// file, as in the program (`ova_core::panics`). One of ours remains a defect.
pub fn forgive_libraries() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let is_ours = info.location().is_none_or(|l| !l.file().contains("/registry/src/"));
        if is_ours || !panics::is_contained() {
            report(info);
        }
    }));
}

/// The first is number 1 in the base, and so on.
pub const PEOPLE: [&str; 3] = ["alice", "bob", "carole"];

/// Stands for the code of the last invitation made, which nobody can guess.
pub const LAST_INVITATION: &str = "+";

struct Person {
    state: ConnState,
    end: LinkEnd,
}

/// A server and those who are logged in to it.
pub struct Scene {
    service: Service,
    people: Vec<Person>,
    invitation: String,
    last: u32,
}

/// What someone received: the answer to their request, or news.
pub type Received = (bool, ServerMsg);

impl Scene {
    /// Everybody has just arrived.
    ///
    /// # Panics
    /// If that cannot be.
    pub async fn new() -> Self {
        let folder: PathBuf = std::env::temp_dir().join(format!("ova-scene-{}", std::process::id()));
        let db = Db::in_memory().unwrap();
        let settings = Settings {
            require_email: false,
            ..Settings::default()
        };
        let store = BlobStore::open(&folder).unwrap();
        let mail = Arc::new(LogMailer::new());
        let service = Service::new(db.clone(), store, mail, SecretKey::generate(), settings);
        let mut scene = Self {
            service,
            people: Vec::new(),
            invitation: String::new(),
            last: 0,
        };
        for (n, name) in (0u8..).zip(PEOPLE) {
            let address = format!("{name}@exemple.fr");
            let made = db.create_user(address, name.into(), name.into(), String::new(), false, 1);
            made.await.unwrap();
            let secret = token::generate_token();
            let hash = token::hash_token(&secret);
            let session = db.create_session(u64::from(n) + 1, hash, "x".into(), i64::MAX / 2);
            session.await.unwrap();
            let (link, end) = Link::new(u64::from(n) + 1);
            let state = scene.service.connect(link, [10, 0, n, 1].into());
            scene.people.push(Person { state, end });
            let token = secret.into();
            scene.ask(usize::from(n), ClientMsg::ResumeSession { token }).await;
            assert!(scene.people[usize::from(n)].state.is_authenticated());
        }
        scene
    }

    /// Someone asks for something. What everybody received because of it, one list each.
    ///
    /// # Panics
    /// If the server does not answer once, or tells of a mistake of its own.
    pub async fn ask(&mut self, who: usize, mut msg: ClientMsg) -> Vec<Vec<Received>> {
        self.last += 1;
        let id = self.last;
        if let ClientMsg::JoinInvite { code } = &mut msg {
            if code == LAST_INVITATION {
                code.clone_from(&self.invitation);
            }
        }
        let what = format!("{msg:?}");
        let state = &mut self.people[who].state;
        self.service.handle(state, ClientFrame { id, msg }).await;
        let mut all = Vec::new();
        for (n, person) in self.people.iter_mut().enumerate() {
            let mut received = Vec::new();
            while let Ok(out) = person.end.messages.try_recv() {
                if let ServerMsg::InviteCreated { code, .. } = &*out.msg {
                    self.invitation.clone_from(code);
                }
                if let ServerMsg::Error { code, detail } = &*out.msg {
                    assert_ne!(*code, ErrorCode::Internal, "{what} → {detail}");
                }
                assert!(out.re.is_none() || (n == who && out.re == Some(id)), "{what}");
                received.push((out.re.is_some(), (*out.msg).clone()));
            }
            while person.end.voice.try_recv().is_ok() {}
            let answers = received.iter().filter(|(is_answer, _)| *is_answer).count();
            assert_eq!(answers, usize::from(n == who), "{what}");
            all.push(received);
        }
        all
    }

    /// Everybody leaves.
    pub async fn end(mut self) {
        for person in &mut self.people {
            self.service.disconnect(&mut person.state).await;
        }
        self.service.housekeeping().await;
    }
}
