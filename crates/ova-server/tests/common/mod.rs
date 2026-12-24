//! Drives the service in-process, one simulated connection at a time.

#![allow(dead_code)] // each test file uses its own part of this

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ova_auth::SecretKey;
use ova_net::CloseCode;
use ova_proto::{
    Channel, ChannelKind, ChatMessage, ClientFrame, ClientMsg, DmId, ErrorCode, MessageTarget,
    Permissions, Role, ServerId, ServerMsg, ServerSnapshot, UserId,
};
use ova_server::hub::{Link, LinkEnd};
use ova_server::{ConnState, Db, LogMailer, Service, Settings};
use ova_store::BlobStore;

pub const PASSWORD: &str = "un bon mot de passe";

/// A server with its own database and files, removed on drop.
pub struct Harness {
    pub svc: Service,
    pub db: Db,
    pub mail: LogMailer,
    pub store: BlobStore,
    dir: PathBuf,
}

impl Harness {
    pub async fn new() -> Self {
        Self::with(|s| s.require_email = false).await
    }

    /// A server whose settings are adjusted first.
    pub async fn with(adjust: impl FnOnce(&mut Settings)) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ova-server-test-{}",
            ova_auth::token::generate_token()
        ));
        let mut settings = Settings::default();
        adjust(&mut settings);
        let db = Db::in_memory().unwrap();
        let store = BlobStore::open(&dir).unwrap();
        let mail = LogMailer::new();
        let svc = Service::new(
            db.clone(),
            store.clone(),
            Arc::new(mail.clone()),
            SecretKey::generate(),
            settings,
        );
        Self {
            svc,
            db,
            mail,
            store,
            dir,
        }
    }

    /// A new connection, from this machine.
    pub fn connect(&self) -> Conn {
        self.connect_from("127.0.0.1")
    }

    /// A new connection from a given address.
    pub fn connect_from(&self, ip: &str) -> Conn {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (link, end) = Link::new(NEXT.fetch_add(1, Ordering::Relaxed));
        let ip: IpAddr = ip.parse().unwrap();
        Conn {
            svc: self.svc.clone(),
            state: self.svc.connect(link.clone(), ip),
            link,
            end,
            last_id: 0,
            events: Vec::new(),
            id: 0,
            token: String::new(),
        }
    }

    /// Create an account and log in.
    pub async fn user(&self, handle: &str) -> Conn {
        // Each from its own network, so that limits per network stay out of the
        // way of tests about something else.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut c = self.connect_from(&format!("10.{}.{}.1", n / 250, n % 250));
        let msg = register(handle);
        assert!(matches!(c.ask(msg).await, ServerMsg::Registered { .. }));
        c.login(handle, PASSWORD).await;
        c
    }

    /// Another device of `user`.
    pub async fn device_of(&self, user: &Conn) -> Conn {
        let mut c = self.connect();
        let token = user.token.clone();
        let r = c
            .ask(ClientMsg::ResumeSession {
                token: token.clone().into(),
            })
            .await;
        assert!(matches!(r, ServerMsg::SessionResumed { .. }), "{r:?}");
        c.id = user.id;
        c.token = token;
        c
    }

    /// The code last mailed to `address`, waiting for it if need be.
    pub async fn code_for(&self, address: &str, mails: usize) -> String {
        for _ in 0..200 {
            if self.mail.sent_to(address).len() >= mails {
                return self
                    .mail
                    .last_code_for(address)
                    .expect("a mail with a code");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no mail for {address}");
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn email_of(handle: &str) -> String {
    format!("{handle}@example.com")
}

pub fn register(handle: &str) -> ClientMsg {
    ClientMsg::Register {
        email: email_of(handle),
        handle: handle.into(),
        display_name: handle.to_uppercase(),
        password: PASSWORD.to_string().into(),
    }
}

pub fn login(handle: &str, password: &str) -> ClientMsg {
    ClientMsg::Login {
        email: email_of(handle),
        password: password.to_string().into(),
        device: "test".into(),
    }
}

/// One simulated connection.
pub struct Conn {
    svc: Service,
    pub state: ConnState,
    pub link: Link,
    pub end: LinkEnd,
    last_id: u32,
    events: Vec<ServerMsg>,
    /// The logged-in user.
    pub id: UserId,
    /// Their session token.
    pub token: String,
}

impl Conn {
    /// Send a request and return its reply. Fails if there is not exactly one:
    /// every test thereby checks that rule. Events are kept for later.
    pub async fn ask(&mut self, msg: ClientMsg) -> ServerMsg {
        self.collect();
        self.last_id += 1;
        let (id, what) = (self.last_id, format!("{msg:?}"));
        self.svc
            .handle(&mut self.state, ClientFrame { id, msg })
            .await;
        let mut replies = Vec::new();
        while let Ok(out) = self.end.messages.try_recv() {
            match out.re {
                Some(re) => {
                    assert_eq!(re, id, "a reply to another request");
                    replies.push((*out.msg).clone());
                }
                None => self.events.push((*out.msg).clone()),
            }
        }
        assert_eq!(replies.len(), 1, "{what} → {replies:?}");
        replies.remove(0)
    }

    fn collect(&mut self) {
        while let Ok(out) = self.end.messages.try_recv() {
            assert_eq!(out.re, None, "an unexpected reply: {:?}", out.msg);
            self.events.push((*out.msg).clone());
        }
    }

    /// The events received since last asked.
    pub fn events(&mut self) -> Vec<ServerMsg> {
        self.collect();
        std::mem::take(&mut self.events)
    }

    /// Expect a request to be refused, with this code.
    pub async fn refused(&mut self, msg: ClientMsg, expected: ErrorCode) {
        let what = format!("{msg:?}");
        match self.ask(msg).await {
            ServerMsg::Error { code, detail } => {
                assert_eq!(code, expected, "{what} → {detail}");
                assert!(!detail.is_empty(), "{what}: refused without a word");
            }
            other => panic!("{what} should be refused, got {other:?}"),
        }
    }

    /// Expect a plain acknowledgement.
    pub async fn done(&mut self, msg: ClientMsg) {
        let what = format!("{msg:?}");
        assert_eq!(self.ask(msg).await, ServerMsg::Done, "{what}");
    }

    pub async fn login(&mut self, handle: &str, password: &str) {
        match self.ask(login(handle, password)).await {
            ServerMsg::LoginOk { session } => {
                self.id = session.user.id;
                self.token = session.token;
            }
            other => panic!("login failed: {other:?}"),
        }
    }

    /// End the connection, as when a client disappears.
    pub async fn hang_up(mut self) {
        self.svc.disconnect(&mut self.state).await;
    }

    /// Why the server wants this connection closed, if it does.
    pub fn closing(&self) -> Option<CloseCode> {
        *self.end.close.borrow()
    }

    // --- Shorthands ------------------------------------------------------

    pub async fn dm(&mut self, other: UserId) -> DmId {
        match self.ask(ClientMsg::OpenDm { user: other }).await {
            ServerMsg::DmOpened { dm } => dm.id,
            other => panic!("{other:?}"),
        }
    }

    pub async fn say(&mut self, target: MessageTarget, body: &str) -> ChatMessage {
        match self.ask(say(target, body)).await {
            ServerMsg::Message { msg } => msg,
            other => panic!("{other:?}"),
        }
    }

    pub async fn history(&mut self, target: MessageTarget) -> Vec<ChatMessage> {
        let msg = ClientMsg::History {
            target,
            before: None,
            limit: 100,
        };
        match self.ask(msg).await {
            ServerMsg::HistoryPage { messages, .. } => messages,
            other => panic!("{other:?}"),
        }
    }

    pub async fn new_server(&mut self, name: &str) -> ServerId {
        match self
            .ask(ClientMsg::CreateServer { name: name.into() })
            .await
        {
            ServerMsg::ServerCreated { server } => server.id,
            other => panic!("{other:?}"),
        }
    }

    pub async fn open(&mut self, server: ServerId) -> ServerSnapshot {
        match self.ask(ClientMsg::OpenServer { server }).await {
            ServerMsg::ServerState { state } => *state,
            other => panic!("{other:?}"),
        }
    }

    pub async fn new_channel(
        &mut self,
        server: ServerId,
        kind: ChannelKind,
        name: &str,
    ) -> Channel {
        let msg = ClientMsg::CreateChannel {
            server,
            kind,
            name: name.into(),
            topic: String::new(),
        };
        match self.ask(msg).await {
            ServerMsg::ChannelCreated { channel } => channel,
            other => panic!("{other:?}"),
        }
    }

    pub async fn new_role(
        &mut self,
        server: ServerId,
        name: &str,
        permissions: Permissions,
    ) -> Role {
        let msg = ClientMsg::CreateRole {
            server,
            name: name.into(),
            color: 0xFF_8800,
            permissions,
        };
        match self.ask(msg).await {
            ServerMsg::RoleCreated { role } => role,
            other => panic!("{other:?}"),
        }
    }

    pub async fn give_role(&mut self, server: ServerId, member: UserId, role: u64) {
        let msg = ClientMsg::AssignRole {
            server,
            member,
            role,
        };
        let r = self.ask(msg).await;
        assert!(matches!(r, ServerMsg::RoleAssigned { .. }), "{r:?}");
    }

    pub async fn invite(&mut self, server: ServerId) -> String {
        let msg = ClientMsg::CreateInvite {
            server,
            expires_in_secs: None,
            max_uses: None,
        };
        match self.ask(msg).await {
            ServerMsg::InviteCreated { code, .. } => code,
            other => panic!("{other:?}"),
        }
    }

    /// Bring `other` into a server.
    pub async fn bring(&mut self, server: ServerId, other: &mut Conn) {
        let code = self.invite(server).await;
        let r = other.ask(ClientMsg::JoinInvite { code }).await;
        assert!(matches!(r, ServerMsg::JoinedServer { .. }), "{r:?}");
    }
}

pub fn say(target: MessageTarget, body: &str) -> ClientMsg {
    ClientMsg::SendMessage {
        target,
        body: body.into(),
        attachments: vec![],
        reply_to: None,
    }
}

/// Forget events that are not the subject of a test.
pub fn quiet<const N: usize>(conns: [&mut Conn; N]) {
    for c in conns {
        c.events();
    }
}
