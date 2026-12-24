//! The authoritative request handlers.
//!
//! One [`Service`] is shared by every connection. Each connection has a
//! [`ConnState`]; [`Service::handle`] processes one request against it. Every handler returns either a message or a
//! [`Fail`], and `handle` sends it: **exactly one reply per request** is a
//! property of the types, not a habit. Events for other people go through the
//! [`Hub`].
//!
//! Every decision — credentials, second factor, membership, permissions — is
//! made here, server-side; the client is never trusted.

mod account;
mod calls;
mod chat;
mod files;
mod guilds;

use std::borrow::Cow;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ova_auth::{AuthError, SecretKey};
use ova_net::CloseCode;
use ova_proto::{
    ClientFrame, ClientMsg, ErrorCode, Presence, RemovalReason, ServerId, ServerInfo, ServerMsg,
    SessionId, UserId, UserProfile,
};
use ova_store::{BlobStore, StoreError};
use tokio::sync::Semaphore;

use crate::access::{AccessCache, GuildAccess};
use crate::calls::Calls;
use crate::db::{Db, DbError};
use crate::hub::{ConnId, Hub, Link};
use crate::limits::{in_words, network_of, Limits};
use crate::mail::Mailer;
use crate::now_ms;

pub(crate) use account::code_tag;
pub use files::ConnFiles;

/// Password hashes computed at the same time. Each takes about 20 MiB and a
/// core, so a flood of logins must queue rather than exhaust the machine.
const PARALLEL_HASHES: usize = 4;

/// How long a login may wait its turn.
const HASH_PATIENCE: Duration = Duration::from_secs(15);

/// What the operator decides.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The server's name, shown to clients, in mails and authenticator apps.
    pub name: String,
    /// Whether an account must confirm its address before logging in.
    pub require_email: bool,
    /// Whether new accounts may be created.
    pub open_registration: bool,
    /// Largest accepted attachment.
    pub max_attachment_bytes: u64,
    /// Average media bitrate allowed per participant.
    pub max_stream_kbps: u32,
    /// How long a device stays signed in without being used.
    pub session_lifetime: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: "Ova".into(),
            require_email: true,
            open_registration: true,
            max_attachment_bytes: 100 * 1024 * 1024,
            max_stream_kbps: 6000,
            session_lifetime: Duration::from_secs(90 * 24 * 3600),
        }
    }
}

/// A refused request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fail {
    code: ErrorCode,
    detail: Cow<'static, str>,
}

/// What a handler returns: the one reply to the request.
pub(crate) type Reply = Result<ServerMsg, Fail>;

/// Shorthand for a refusal with a message for the user, in French.
pub(crate) fn fail(code: ErrorCode, detail: impl Into<Cow<'static, str>>) -> Fail {
    Fail {
        code,
        detail: detail.into(),
    }
}

/// Turn a limiter's verdict into a refusal.
pub(crate) fn limited(verdict: Result<(), Duration>) -> Result<(), Fail> {
    verdict.map_err(|wait| {
        fail(
            ErrorCode::RateLimited,
            format!("trop de tentatives : réessayez dans {}", in_words(wait)),
        )
    })
}

fn internal(what: &str, e: &dyn std::fmt::Display) -> Fail {
    tracing::error!("{what}: {e}");
    fail(ErrorCode::Internal, "erreur interne du serveur")
}

impl From<DbError> for Fail {
    fn from(e: DbError) -> Self {
        internal("base de données", &e)
    }
}

impl From<StoreError> for Fail {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound(_) => fail(ErrorCode::NotFound, "fichier introuvable"),
            StoreError::InvalidHash(_) => {
                fail(ErrorCode::Protocol, "empreinte de fichier invalide")
            }
            StoreError::HashMismatch { .. } | StoreError::SizeMismatch { .. } => fail(
                ErrorCode::Protocol,
                "le contenu reçu n'est pas celui annoncé",
            ),
            StoreError::Full => fail(
                ErrorCode::TooLarge,
                "l'espace de stockage du serveur est plein",
            ),
            StoreError::Io(e) => internal("stockage", &e),
        }
    }
}

impl From<AuthError> for Fail {
    fn from(e: AuthError) -> Self {
        match e {
            AuthError::WeakPassword(why) => {
                fail(ErrorCode::Invalid, format!("mot de passe refusé : {why}"))
            }
            AuthError::InvalidHandle(why) => {
                fail(ErrorCode::Invalid, format!("identifiant refusé : {why}"))
            }
            AuthError::InvalidEmail => fail(ErrorCode::Invalid, "adresse e-mail invalide"),
            AuthError::Hash(_) | AuthError::Totp(_) | AuthError::Crypto => {
                internal("cryptographie", &e)
            }
        }
    }
}

/// An authenticated caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Caller {
    /// Who.
    pub user: UserId,
    /// Through which session.
    pub session: SessionId,
    /// On which connection.
    pub conn: ConnId,
}

/// A connection's authentication stage.
#[derive(Debug)]
enum Stage {
    /// Not authenticated.
    Anonymous,
    /// Password accepted; waiting for the second factor.
    AwaitingTotp {
        profile: UserProfile,
        device: String,
    },
    /// Fully authenticated.
    Authenticated { user: UserId, session: SessionId },
}

/// Per-connection state, owned by the task that reads its requests.
#[derive(Debug)]
pub struct ConnState {
    link: Link,
    /// The peer's network, for rate limiting.
    network: IpAddr,
    stage: Stage,
    files: Arc<ConnFiles>,
}

impl ConnState {
    /// Whether the connection has logged in.
    #[must_use]
    pub fn is_authenticated(&self) -> bool {
        matches!(self.stage, Stage::Authenticated { .. })
    }

    /// The connection's file transfers, shared with the task that carries them.
    #[must_use]
    pub fn files(&self) -> &Arc<ConnFiles> {
        &self.files
    }

    fn caller(&self) -> Result<Caller, Fail> {
        match self.stage {
            Stage::Authenticated { user, session } => Ok(Caller {
                user,
                session,
                conn: self.link.id(),
            }),
            _ => Err(fail(ErrorCode::NotAuthenticated, "connectez-vous d'abord")),
        }
    }
}

/// The server's logic and state. Clones share everything.
#[derive(Debug, Clone)]
pub struct Service {
    db: Db,
    hub: Arc<Hub>,
    calls: Arc<Calls>,
    access: Arc<AccessCache>,
    mailer: Arc<dyn Mailer>,
    store: BlobStore,
    key: Arc<SecretKey>,
    settings: Arc<Settings>,
    limits: Arc<Limits>,
    hashing: Arc<Semaphore>,
    /// Held while telling how things are now: who is there, who is in a call. Of
    /// two things told at once, the older could otherwise be heard last, and
    /// believed until the next change.
    telling: Arc<Mutex<()>>,
    /// The same for what is read from the database: conversations, names, and who
    /// belongs to a server.
    describing: Arc<tokio::sync::Mutex<()>>,
}

impl Service {
    /// Construct the service.
    #[must_use]
    pub fn new(
        db: Db,
        store: BlobStore,
        mailer: Arc<dyn Mailer>,
        key: SecretKey,
        settings: Settings,
    ) -> Self {
        Self::with_limits(db, store, mailer, key, settings, Limits::default())
    }

    /// Construct the service with other limits than the usual ones.
    #[must_use]
    pub fn with_limits(
        db: Db,
        store: BlobStore,
        mailer: Arc<dyn Mailer>,
        key: SecretKey,
        settings: Settings,
        limits: Limits,
    ) -> Self {
        Self {
            db,
            hub: Arc::default(),
            calls: Arc::new(Calls::new(settings.max_stream_kbps)),
            access: Arc::default(),
            mailer,
            store,
            key: Arc::new(key),
            settings: Arc::new(settings),
            limits: Arc::new(limits),
            hashing: Arc::new(Semaphore::new(PARALLEL_HASHES)),
            telling: Arc::default(),
            describing: Arc::default(),
        }
    }

    fn telling(&self) -> MutexGuard<'_, ()> {
        self.telling.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `(authenticated connections, distinct users online)`.
    #[must_use]
    pub fn online(&self) -> (usize, usize) {
        self.hub.counts()
    }

    /// Begin serving a connection from `ip`.
    #[must_use]
    pub fn connect(&self, link: Link, ip: IpAddr) -> ConnState {
        ConnState {
            link,
            network: network_of(ip),
            stage: Stage::Anonymous,
            files: Arc::new(ConnFiles::default()),
        }
    }

    /// Process one request and send its reply.
    pub async fn handle(&self, st: &mut ConnState, frame: ClientFrame) {
        let reply = match self.dispatch(st, frame.msg).await {
            Ok(msg) => msg,
            Err(f) => ServerMsg::error(f.code, f.detail),
        };
        let logged_in = matches!(
            reply,
            ServerMsg::LoginOk { .. } | ServerMsg::SessionResumed { .. }
        );
        let told = match &reply {
            ServerMsg::VoiceState { .. }
            | ServerMsg::DmOpened { .. }
            | ServerMsg::DmRemoved { .. }
            | ServerMsg::JoinedServer { .. } => Some(reply.clone()),
            _ => None,
        };
        st.link.reply(frame.id, reply).await;
        if logged_in {
            // Only now, so that events never precede the login they depend on.
            self.go_online(st).await;
        }
        if let (Some(told), Ok(me)) = (told, st.caller()) {
            if let Err(e) = self.correct(&st.link, me.user, told).await {
                tracing::warn!("état non confirmé : {}", e.detail);
            }
        }
    }

    /// `told` was just answered to `me`, and describes something that may have changed
    /// before the answer left: the change was then heard too early, and must be told
    /// again.
    async fn correct(&self, link: &Link, me: UserId, told: ServerMsg) -> Result<(), Fail> {
        match told {
            ServerMsg::VoiceState {
                target,
                participants: told,
            } => {
                let _turn = self.telling();
                let participants = self.calls.participants(target);
                if participants != told {
                    link.push(&Arc::new(ServerMsg::VoiceState {
                        target,
                        participants,
                    }));
                }
            }
            ServerMsg::DmOpened { dm: told } => {
                let _turn = self.describing.lock().await;
                let now = self.db.dm_summary(told.id).await?;
                match now.filter(|dm| dm.participants.iter().any(|p| p.id == me)) {
                    Some(dm) if dm == told => {}
                    Some(dm) => link.push(&Arc::new(ServerMsg::DmOpened { dm })),
                    None => link.push(&Arc::new(ServerMsg::DmRemoved { dm: told.id })),
                }
            }
            ServerMsg::DmRemoved { dm } => {
                let _turn = self.describing.lock().await;
                let now = self.db.dm_summary(dm).await?;
                if let Some(dm) = now.filter(|dm| dm.participants.iter().any(|p| p.id == me)) {
                    link.push(&Arc::new(ServerMsg::DmOpened { dm }));
                }
            }
            ServerMsg::JoinedServer { server } => {
                let _turn = self.describing.lock().await;
                if self.db.member(server.id, me).await?.is_none() {
                    link.push(&Arc::new(ServerMsg::ServerRemoved {
                        server: server.id,
                        reason: RemovalReason::Kicked,
                    }));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Clean up after a connection that ended.
    pub async fn disconnect(&self, st: &mut ConnState) {
        let conn = st.link.id();
        if let Some(target) = self.calls.leave(conn) {
            self.announce_call(target).await;
        }
        if let Stage::Authenticated { session, .. } = st.stage {
            let _ = self.db.touch_session(session, now_ms()).await;
        }
        self.go_offline(st).await;
    }

    /// Relay a media datagram received from a connection.
    pub fn relay_media(&self, conn: ConnId, datagram: &[u8]) {
        self.calls.relay(conn, datagram);
    }

    /// Periodic cleaning: abandoned accounts, sessions, codes, invites and files.
    pub async fn housekeeping(&self) {
        const UNVERIFIED_LIFETIME_MS: i64 = 48 * 3600 * 1000;
        const ORPHAN_GRACE: Duration = Duration::from_secs(6 * 3600);
        let now = now_ms();
        let idle = i64::try_from(self.settings.session_lifetime.as_millis()).unwrap_or(i64::MAX);
        let report = |what: &str, r: Result<usize, String>| match r {
            Ok(0) => {}
            Ok(n) => tracing::info!("nettoyage : {n} {what}"),
            Err(e) => tracing::error!("nettoyage ({what}) impossible : {e}"),
        };
        if self.settings.require_email {
            let r = self.db.purge_unverified(now - UNVERIFIED_LIFETIME_MS).await;
            report("comptes jamais activés", r.map_err(|e| e.to_string()));
        }
        let r = self
            .db
            .expire_sessions(now.saturating_sub(idle), now - account::CODE_LIFETIME_MS)
            .await;
        report("sessions expirées", r.map_err(|e| e.to_string()));
        let r = self.db.purge_invites(now).await;
        report("invitations expirées", r.map_err(|e| e.to_string()));
        report("fichiers orphelins", self.sweep_blobs(ORPHAN_GRACE).await);
    }

    /// Nobody can ask for this much by hand. Whoever does waits: otherwise they would
    /// drown the others, or take the server from them.
    async fn slow_down(&self, user: UserId, msg: &ClientMsg) {
        use ClientMsg as M;
        let pace = match msg {
            // What others are told of, unless it is limited elsewhere.
            M::UpdateProfile { .. }
            | M::RenameGroup { .. }
            | M::AddToGroup { .. }
            | M::LeaveGroup { .. }
            | M::DeleteMessage { .. }
            | M::Typing { .. }
            | M::RenameServer { .. }
            | M::LeaveServer { .. }
            | M::TransferServer { .. }
            | M::CreateChannel { .. }
            | M::UpdateChannel { .. }
            | M::DeleteChannel { .. }
            | M::CreateRole { .. }
            | M::UpdateRole { .. }
            | M::DeleteRole { .. }
            | M::AssignRole { .. }
            | M::UnassignRole { .. }
            | M::SetNickname { .. }
            | M::KickMember { .. }
            | M::BanMember { .. }
            | M::SetChannelPermissions { .. }
            | M::ClearChannelPermissions { .. }
            | M::LeaveVoice
            | M::SetMute { .. }
            | M::SetVideo { .. } => &self.limits.signals,
            // What takes the server some reading.
            M::Sync
            | M::OpenServer { .. }
            | M::History { .. }
            | M::ListSessions
            | M::ListServers
            | M::ListChannels { .. }
            | M::ListChannelPermissions { .. }
            | M::ListRoles { .. }
            | M::ListMembers { .. }
            | M::ListInvites { .. }
            | M::ListBans { .. } => &self.limits.readings,
            _ => return,
        };
        pace.wait(&user).await;
    }

    async fn dispatch(&self, st: &mut ConnState, msg: ClientMsg) -> Reply {
        use ClientMsg as M;
        if let Ok(me) = st.caller() {
            self.slow_down(me.user, &msg).await;
        }
        match msg {
            // --- Before login
            M::Ping => Ok(ServerMsg::Pong),
            M::Hello => Ok(ServerMsg::Welcome { info: self.info() }),
            M::Register {
                email,
                handle,
                display_name,
                password,
            } => {
                self.register(st, &email, handle, &display_name, password)
                    .await
            }
            M::VerifyEmail { email, code } => self.verify_email(st, &email, code).await,
            M::ResendVerification { email } => self.resend_verification(st, &email).await,
            M::RequestPasswordReset { email } => self.request_password_reset(st, &email).await,
            M::ResetPassword {
                email,
                code,
                new_password,
            } => self.reset_password(st, &email, code, new_password).await,
            M::Login {
                email,
                password,
                device,
            } => self.login(st, &email, password, &device).await,
            M::TotpVerify { code } => self.totp_verify(st, code).await,
            M::ResumeSession { token } => self.resume(st, token).await,

            // --- Account
            M::Logout => self.logout(st).await,
            M::Sync => self.sync(st.caller()?).await,
            M::UpdateProfile { display_name } => {
                self.update_profile(st.caller()?, &display_name).await
            }
            M::ChangePassword {
                current,
                new_password,
            } => {
                self.change_password(st.caller()?, current, new_password)
                    .await
            }
            M::TotpEnrollBegin { password } => self.enroll_begin(st.caller()?, password).await,
            M::TotpEnrollConfirm { code } => self.enroll_confirm(st.caller()?, code).await,
            M::TotpDisable { password, code } => {
                self.totp_disable(st.caller()?, password, code).await
            }
            M::ListSessions => self.list_sessions(st.caller()?).await,
            M::RevokeSession { session } => self.revoke_session(st.caller()?, session).await,

            // --- People and conversations
            M::SearchUser { handle } => self.search_user(st.caller()?, &handle).await,
            M::OpenDm { user } => self.open_dm(st.caller()?, user).await,
            M::CreateGroup { name, members } => {
                self.create_group(st.caller()?, name, members).await
            }
            M::RenameGroup { dm, name } => self.rename_group(st.caller()?, dm, name).await,
            M::AddToGroup { dm, user } => self.add_to_group(st.caller()?, dm, user).await,
            M::LeaveGroup { dm } => self.leave_group(st.caller()?, dm).await,

            // --- Messages
            M::SendMessage {
                target,
                body,
                attachments,
                reply_to,
            } => {
                let files = st.files.clone();
                self.send_message(st.caller()?, &files, target, &body, attachments, reply_to)
                    .await
            }
            M::EditMessage { message, body } => {
                self.edit_message(st.caller()?, message, &body).await
            }
            M::DeleteMessage { message } => self.delete_message(st.caller()?, message).await,
            M::History {
                target,
                before,
                limit,
            } => self.history(st.caller()?, target, before, limit).await,
            M::MarkRead { target, up_to } => self.mark_read(st.caller()?, target, up_to).await,
            M::Typing { target } => self.typing(st.caller()?, target).await,

            // --- Attachments
            M::AttachOffer { hash, size } => self.attach_offer(st, hash, size).await,
            M::AttachProof { hash, window } => self.attach_proof(st, hash, window).await,
            M::AttachUpload { hash, bytes } => self.attach_upload(st, hash, bytes).await,
            M::AttachFetch { message, hash } => self.attach_fetch(st, message, hash).await,

            // --- Servers
            M::ListServers => self.list_servers(st.caller()?).await,
            M::CreateServer { name } => self.create_server(st.caller()?, &name).await,
            M::OpenServer { server } => self.open_server(st.caller()?, server).await,
            M::RenameServer { server, name } => {
                self.rename_server(st.caller()?, server, &name).await
            }
            M::DeleteServer { server } => self.delete_server(st.caller()?, server).await,
            M::LeaveServer { server } => self.leave_server(st.caller()?, server).await,
            M::TransferServer { server, to } => {
                self.transfer_server(st.caller()?, server, to).await
            }
            M::CreateChannel {
                server,
                kind,
                name,
                topic,
            } => {
                self.create_channel(st.caller()?, server, kind, &name, &topic)
                    .await
            }
            M::UpdateChannel {
                channel,
                name,
                topic,
                position,
            } => {
                self.update_channel(st.caller()?, channel, &name, &topic, position)
                    .await
            }
            M::DeleteChannel { channel } => self.delete_channel(st.caller()?, channel).await,
            M::ListChannels { server } => self.list_channels(st.caller()?, server).await,
            M::CreateRole {
                server,
                name,
                color,
                permissions,
            } => {
                self.create_role(st.caller()?, server, &name, color, permissions)
                    .await
            }
            M::UpdateRole {
                role,
                name,
                color,
                permissions,
                position,
            } => {
                self.update_role(st.caller()?, role, &name, color, permissions, position)
                    .await
            }
            M::DeleteRole { role } => self.delete_role(st.caller()?, role).await,
            M::ListRoles { server } => self.list_roles(st.caller()?, server).await,
            M::AssignRole {
                server,
                member,
                role,
            } => {
                self.assign_role(st.caller()?, server, member, role, true)
                    .await
            }
            M::UnassignRole {
                server,
                member,
                role,
            } => {
                self.assign_role(st.caller()?, server, member, role, false)
                    .await
            }
            M::ListMembers { server } => self.list_members(st.caller()?, server).await,
            M::SetNickname {
                server,
                member,
                nickname,
            } => {
                self.set_nickname(st.caller()?, server, member, nickname)
                    .await
            }
            M::KickMember { server, member } => {
                self.remove_member(st.caller()?, server, member, None).await
            }
            M::BanMember {
                server,
                member,
                reason,
            } => {
                self.remove_member(st.caller()?, server, member, Some(&reason))
                    .await
            }
            M::UnbanMember { server, user } => self.unban(st.caller()?, server, user).await,
            M::ListBans { server } => self.list_bans(st.caller()?, server).await,
            M::CreateInvite {
                server,
                expires_in_secs,
                max_uses,
            } => {
                self.create_invite(st.caller()?, server, expires_in_secs, max_uses)
                    .await
            }
            M::ListInvites { server } => self.list_invites(st.caller()?, server).await,
            M::RevokeInvite { server, code } => {
                self.revoke_invite(st.caller()?, server, &code).await
            }
            M::JoinInvite { code } => self.join_invite(st.caller()?, &code).await,
            M::SetChannelPermissions {
                channel,
                target,
                allow,
                deny,
            } => {
                self.set_channel_permissions(st.caller()?, channel, target, allow, deny)
                    .await
            }
            M::ClearChannelPermissions { channel, target } => {
                use ova_proto::Permissions as P;
                self.set_channel_permissions(st.caller()?, channel, target, P::empty(), P::empty())
                    .await
            }
            M::ListChannelPermissions { channel } => {
                self.list_channel_permissions(st.caller()?, channel).await
            }

            // --- Calls
            M::JoinVoice { target } => {
                let link = st.link.clone();
                self.join_voice(st.caller()?, link, target).await
            }
            M::LeaveVoice => self.leave_voice(st.caller()?).await,
            M::SetMute { muted } => self.set_mute(st.caller()?, muted).await,
            M::SetVideo { source, on } => self.set_video(st.caller()?, source, on).await,
            M::WatchVideo { user, source, on } => self.watch_video(st.caller()?, user, source, on),
            M::RequestKeyframe { user, source } => {
                self.request_keyframe(st.caller()?, user, source)
            }
            M::ResendVideo {
                user,
                source,
                packets,
            } => self.resend_video(st.caller()?, user, source, &packets),
        }
    }

    fn info(&self) -> ServerInfo {
        ServerInfo {
            name: self.settings.name.clone(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            open_registration: self.settings.open_registration,
            email_verification: self.settings.require_email,
            email_available: self.mailer.delivers(),
            max_attachment_bytes: self.settings.max_attachment_bytes,
            max_stream_kbps: self.settings.max_stream_kbps,
        }
    }

    // --- Permissions -----------------------------------------------------

    /// What determines permissions in `server`, from memory or the database.
    async fn access(&self, server: ServerId) -> Result<Option<Arc<GuildAccess>>, Fail> {
        let generation = match self.access.get(server) {
            Ok(known) => return Ok(Some(known)),
            Err(generation) => generation,
        };
        let Some(loaded) = self.db.load_access(server).await? else {
            return Ok(None);
        };
        let loaded = Arc::new(loaded);
        self.access.store(&loaded, generation);
        Ok(Some(loaded))
    }

    /// Like [`Service::access`], for a member. To anyone else, the server does
    /// not exist.
    async fn access_as_member(
        &self,
        server: ServerId,
        user: UserId,
    ) -> Result<Arc<GuildAccess>, Fail> {
        self.access(server)
            .await?
            .filter(|a| a.is_member(user))
            .ok_or_else(|| fail(ErrorCode::NotFound, "serveur inconnu"))
    }

    // --- Presence --------------------------------------------------------

    /// Everyone who shares a conversation or a server with `user`.
    async fn acquaintances(&self, user: UserId) -> Result<Vec<UserId>, Fail> {
        let mut out: std::collections::HashSet<UserId> =
            self.db.dm_peers(user).await?.into_iter().collect();
        for server in self.db.list_servers(user).await? {
            if let Some(a) = self.access(server.id).await? {
                out.extend(a.members.keys());
            }
        }
        out.remove(&user);
        Ok(out.into_iter().collect())
    }

    async fn go_online(&self, st: &ConnState) {
        let Stage::Authenticated { user, session } = st.stage else {
            return;
        };
        if self.hub.register(st.link.clone(), user, session) {
            self.announce_presence(user).await;
        }
    }

    async fn go_offline(&self, st: &mut ConnState) {
        st.stage = Stage::Anonymous;
        if let Some(user) = self.hub.unregister(st.link.id()) {
            self.announce_presence(user).await;
        }
    }

    async fn announce_presence(&self, user: UserId) {
        if let Ok(people) = self.acquaintances(user).await {
            self.tell_presence(people, user);
        }
    }

    /// Tell `people` whether `user` is there.
    fn tell_presence(&self, people: impl IntoIterator<Item = UserId>, user: UserId) {
        let _turn = self.telling();
        let presence = if self.hub.is_online(user) {
            Presence::Online
        } else {
            Presence::Offline
        };
        self.hub
            .push(people, None, ServerMsg::Presence { user, presence });
    }

    /// End sessions: whoever uses them is told, then disconnected.
    fn end_sessions(&self, sessions: &[SessionId]) {
        self.hub.end_sessions(sessions);
    }

    /// Close a connection that stayed anonymous for too long.
    pub fn close_unauthenticated(&self, st: &ConnState) {
        if !st.is_authenticated() {
            st.link.close(CloseCode::Unauthenticated);
        }
    }
}
