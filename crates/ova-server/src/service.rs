//! The authoritative request handlers.
//!
//! One [`Service`] (cheap to clone — all shared state is behind `Arc`) is shared
//! by every connection. Each connection keeps a small [`ConnState`] (its auth
//! stage and failed-attempt counter); [`Service::handle`] processes one
//! [`ClientMsg`] against it, replying through the connection's outbox and
//! pushing deliveries to other users through the [`Hub`]. Every decision —
//! credentials, 2FA, DM membership — is made here, server-side; the client is
//! never trusted.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ova_auth::policy;
use ova_auth::{password, recovery, secretbox, token, totp, SecretKey};
use ova_proto::{
    Attachment, ChannelId, ChannelKind, ClientMsg, ErrorCode, MessageId, MessageTarget,
    OverrideTarget, Permissions, Presence, RoleId, ServerId, ServerMsg, SessionGrant, UserId,
    UserProfile, VideoSource,
};
use ova_store::{BlobStore, Challenge};

use crate::voice::{MediaHub, VoiceRooms};

use crate::db::{CreateUser, Db};
use crate::hub::{ConnId, Hub, Outbox};
use crate::mailer::Mailer;
use crate::now_ms;

/// Fail-closed limits.
const MAX_FAILS: u32 = 8;
const MAX_BODY: usize = 4000;
const MAX_GROUP_MEMBERS: usize = 50;
const MAX_ATTACHMENTS: usize = 10;
const MAX_NAME: usize = 255;
const MAX_MIME: usize = 128;
/// Largest single attachment accepted in M3 (buffered whole-file; streaming is
/// a documented evolution, ADR-0023).
const MAX_ATTACH_BYTES: u64 = 32 * 1024 * 1024;
const DEVICE: &str = "ova-tui";

/// Shared, cheaply-cloneable server service.
#[derive(Clone)]
pub struct Service {
    db: Db,
    hub: Arc<Hub>,
    mailer: Arc<dyn Mailer>,
    store: BlobStore,
    voice: Arc<VoiceRooms>,
    media: Arc<MediaHub>,
    key: Arc<SecretKey>,
    issuer: Arc<str>,
    require_verification: bool,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service")
            .field("require_verification", &self.require_verification)
            .finish_non_exhaustive()
    }
}

/// A connection's authentication stage.
#[derive(Debug)]
enum Stage {
    /// Not authenticated.
    Anon,
    /// Password accepted; waiting for the TOTP (or recovery) code.
    AwaitingTotp { user: UserId, profile: UserProfile },
    /// Fully authenticated.
    Authed { user: UserId, session_id: i64 },
}

/// Per-connection mutable state.
#[derive(Debug)]
pub struct ConnState {
    stage: Stage,
    fails: u32,
    /// Blob hashes this connection may reference: it has either uploaded them
    /// or proven possession this session. Referencing an attachment not in this
    /// set is refused, so a client cannot attach content it does not hold.
    unlocked: HashSet<String>,
    /// Outstanding possession challenges, keyed by blob hash.
    challenges: HashMap<String, Challenge>,
}

impl ConnState {
    /// A fresh, anonymous connection.
    #[must_use]
    pub fn new() -> Self {
        Self {
            stage: Stage::Anon,
            fails: 0,
            unlocked: HashSet::new(),
            challenges: HashMap::new(),
        }
    }
}

impl Default for ConnState {
    fn default() -> Self {
        Self::new()
    }
}

impl Service {
    /// Construct the service.
    #[must_use]
    pub fn new(
        db: Db,
        hub: Arc<Hub>,
        mailer: Arc<dyn Mailer>,
        store: BlobStore,
        key: SecretKey,
        issuer: impl Into<Arc<str>>,
        require_verification: bool,
    ) -> Self {
        Self {
            db,
            hub,
            mailer,
            store,
            voice: Arc::new(VoiceRooms::new()),
            media: Arc::new(MediaHub::new()),
            key: Arc::new(key),
            issuer: issuer.into(),
            require_verification,
        }
    }

    /// The media hub, so the transport can register/unregister a connection's
    /// datagram outbox and the relay can reach it.
    #[must_use]
    pub fn media(&self) -> &Arc<MediaHub> {
        &self.media
    }

    /// Relay an inbound media datagram from `conn` to the other participants of
    /// its voice channel (the SFU forward — no transcoding). Silently does
    /// nothing if the sender may not be heard (not seated, no `SPEAK`, muted).
    pub fn relay_media(&self, conn: ConnId, datagram: Vec<u8>) {
        // Read only the transport stream tag (audio vs video) to route and gate;
        // the payload stays opaque to the SFU.
        let stream = ova_media::MediaPacket::peek_stream(&datagram);
        let targets = self.voice.forward_targets(conn, stream);
        let Some((last, rest)) = targets.split_last() else {
            return;
        };
        for &target in rest {
            self.media.send_to(target, datagram.clone());
        }
        self.media.send_to(*last, datagram); // move into the final send
    }

    /// Handle one client message for connection `conn_id`.
    pub async fn handle(&self, conn_id: ConnId, tx: &Outbox, st: &mut ConnState, msg: ClientMsg) {
        match msg {
            ClientMsg::Ping => send(tx, ServerMsg::Pong),
            ClientMsg::Register {
                email,
                handle,
                display_name,
                password,
            } => {
                self.register(tx, email, handle, display_name, password)
                    .await;
            }
            ClientMsg::VerifyEmail { token } => self.verify_email(tx, token).await,
            ClientMsg::Login { email, password } => {
                self.login(conn_id, tx, st, email, password).await;
            }
            ClientMsg::TotpVerify { code } => self.totp_verify(conn_id, tx, st, code).await,
            ClientMsg::ResumeSession { token } => self.resume(conn_id, tx, st, token).await,
            ClientMsg::Logout => self.logout(conn_id, tx, st).await,
            ClientMsg::TotpEnrollBegin => self.enroll_begin(tx, st).await,
            ClientMsg::TotpEnrollConfirm { code } => self.enroll_confirm(tx, st, code).await,
            ClientMsg::SearchUser { handle } => self.search(tx, st, handle).await,
            ClientMsg::OpenDm { user } => self.open_dm(tx, st, user).await,
            ClientMsg::SendMessage {
                target,
                body,
                attachments,
                nonce,
            } => {
                self.send_message(tx, st, target, body, attachments, nonce)
                    .await;
            }
            ClientMsg::AttachOffer {
                hash,
                size,
                mime,
                name,
            } => self.attach_offer(tx, st, hash, size, mime, name).await,
            ClientMsg::AttachProof { hash, window } => {
                self.attach_proof(tx, st, hash, window).await;
            }
            ClientMsg::AttachUpload { hash, bytes } => {
                self.attach_upload(tx, st, hash, bytes).await;
            }
            ClientMsg::History {
                target,
                before,
                limit,
            } => {
                self.history(tx, st, target, before, limit).await;
            }
            ClientMsg::CreateGroup { name, members } => {
                self.create_group(tx, st, name, members).await;
            }
            ClientMsg::ListServers => self.list_servers(tx, st).await,
            ClientMsg::CreateServer { name } => self.create_server(tx, st, name).await,
            ClientMsg::CreateChannel {
                server,
                kind,
                name,
                topic,
            } => self.create_channel(tx, st, server, kind, name, topic).await,
            ClientMsg::ListChannels { server } => self.list_channels(tx, st, server).await,
            ClientMsg::CreateRole {
                server,
                name,
                color,
                permissions,
            } => {
                self.create_role(tx, st, server, name, color, permissions)
                    .await;
            }
            ClientMsg::ListRoles { server } => self.list_roles(tx, st, server).await,
            ClientMsg::AssignRole {
                server,
                member,
                role,
            } => self.assign_role(tx, st, server, member, role).await,
            ClientMsg::ListMembers { server } => self.list_members(tx, st, server).await,
            ClientMsg::CreateInvite { server } => self.create_invite(tx, st, server).await,
            ClientMsg::JoinInvite { code } => self.join_invite(tx, st, code).await,
            ClientMsg::JoinVoice { channel } => self.join_voice(conn_id, tx, st, channel).await,
            ClientMsg::LeaveVoice => self.leave_voice(conn_id, tx, st).await,
            ClientMsg::SetMute { muted } => self.set_mute(conn_id, tx, st, muted).await,
            ClientMsg::SetVideo { source, on } => self.set_video(conn_id, tx, st, source, on).await,
            ClientMsg::SetChannelPermissions {
                channel,
                target,
                allow,
                deny,
            } => {
                self.set_channel_permissions(tx, st, channel, target, allow, deny)
                    .await;
            }
            ClientMsg::ClearChannelPermissions { channel, target } => {
                self.clear_channel_permissions(tx, st, channel, target)
                    .await;
            }
            ClientMsg::ListChannelPermissions { channel } => {
                self.list_channel_permissions(tx, st, channel).await;
            }
        }
    }

    /// Clean up a dropped connection: leave any voice channel (notifying peers),
    /// drop its media outbox, and mark it offline.
    pub async fn disconnect(&self, conn_id: ConnId) {
        self.leave_voice_conn(conn_id);
        self.media.unregister(conn_id);
        self.go_offline(conn_id).await;
    }

    async fn register(
        &self,
        tx: &Outbox,
        email: String,
        handle: String,
        display_name: String,
        password_pt: String,
    ) {
        if policy::validate_email(&email).is_err() {
            return err(tx, ErrorCode::Protocol, "adresse email invalide");
        }
        if policy::validate_handle(&handle).is_err() {
            return err(
                tx,
                ErrorCode::Protocol,
                "handle invalide (a-z, 0-9, _, 3-32)",
            );
        }
        if policy::validate_password(&password_pt).is_err() {
            return err(tx, ErrorCode::Protocol, "mot de passe trop court (min 8)");
        }
        let display_name = if display_name.trim().is_empty() {
            handle.clone()
        } else {
            display_name
        };
        let phc = match hash_pw(password_pt).await {
            Ok(h) => h,
            Err(_) => return err(tx, ErrorCode::Internal, "hachage"),
        };
        match self
            .db
            .create_user(email.clone(), handle, display_name, phc, now_ms())
            .await
        {
            Ok(CreateUser::Ok(id)) => {
                let tok = token::generate_token();
                let _ = self
                    .db
                    .store_email_token(token::hash_token(&tok), id, now_ms())
                    .await;
                self.mailer.send_verification(&email, &tok);
                send(
                    tx,
                    ServerMsg::Registered {
                        needs_email_verification: self.require_verification,
                    },
                );
            }
            Ok(CreateUser::HandleTaken) => err(tx, ErrorCode::HandleTaken, "handle déjà pris"),
            Ok(CreateUser::EmailTaken) => err(tx, ErrorCode::EmailTaken, "email déjà enregistré"),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn verify_email(&self, tx: &Outbox, token_pt: String) {
        match self
            .db
            .consume_email_token(token::hash_token(&token_pt))
            .await
        {
            Ok(Some(user)) => {
                if self.db.set_email_verified(user).await.is_ok() {
                    send(tx, ServerMsg::EmailVerified);
                } else {
                    err(tx, ErrorCode::Internal, "base de données");
                }
            }
            Ok(None) => err(tx, ErrorCode::NotFound, "jeton invalide ou expiré"),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn login(
        &self,
        conn_id: ConnId,
        tx: &Outbox,
        st: &mut ConnState,
        email: String,
        password_pt: String,
    ) {
        if st.fails >= MAX_FAILS {
            return err(tx, ErrorCode::RateLimited, "trop de tentatives");
        }
        let row = match self.db.auth_by_email(email).await {
            Ok(r) => r,
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        };
        let verified_row = match row {
            Some(r) if verify_pw(password_pt, r.phc.clone()).await => Some(r),
            _other => {
                // Spend comparable time to avoid revealing whether the email exists.
                let _ = hash_pw("timing-equalizer".to_string()).await;
                None
            }
        };
        let Some(r) = verified_row else {
            st.fails += 1;
            return err(tx, ErrorCode::BadCredentials, "identifiants invalides");
        };
        if self.require_verification && !r.email_verified {
            return err(tx, ErrorCode::Unverified, "email non vérifié");
        }
        match self.db.get_totp(r.id).await {
            Ok(Some((_, true))) => {
                st.stage = Stage::AwaitingTotp {
                    user: r.id,
                    profile: r.profile,
                };
                send(tx, ServerMsg::TotpRequired);
            }
            _ => self.finish_login(conn_id, tx, st, r.profile).await,
        }
    }

    async fn totp_verify(&self, conn_id: ConnId, tx: &Outbox, st: &mut ConnState, code: String) {
        let (user, profile) = match &st.stage {
            Stage::AwaitingTotp { user, profile } => (*user, profile.clone()),
            _ => return err(tx, ErrorCode::NotAuthenticated, "aucun login en cours"),
        };
        if st.fails >= MAX_FAILS {
            return err(tx, ErrorCode::RateLimited, "trop de tentatives");
        }
        let Some(secret_b32) = self.totp_secret(user).await else {
            return err(tx, ErrorCode::Internal, "secret TOTP");
        };
        if totp::verify(&secret_b32, &code).unwrap_or(false) {
            return self.finish_login(conn_id, tx, st, profile).await;
        }
        if let Ok(hashes) = self.db.unused_recovery_hashes(user).await {
            for h in hashes {
                if recovery::verify_code(&code, &h) {
                    let _ = self.db.use_recovery_code(user, h).await;
                    return self.finish_login(conn_id, tx, st, profile).await;
                }
            }
        }
        st.fails += 1;
        err(tx, ErrorCode::InvalidTotp, "code invalide");
    }

    async fn resume(&self, conn_id: ConnId, tx: &Outbox, st: &mut ConnState, token_pt: String) {
        match self.db.session_by_token(token::hash_token(&token_pt)).await {
            Ok(Some((session_id, user))) => match self.db.profile_by_id(user).await {
                Ok(Some(profile)) => {
                    st.stage = Stage::Authed { user, session_id };
                    st.fails = 0;
                    send(tx, ServerMsg::SessionResumed { user: profile });
                    self.go_online(conn_id, user, tx).await;
                }
                _ => err(tx, ErrorCode::Internal, "profil"),
            },
            Ok(None) => err(
                tx,
                ErrorCode::NotAuthenticated,
                "session invalide ou révoquée",
            ),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn logout(&self, conn_id: ConnId, tx: &Outbox, st: &mut ConnState) {
        if let Stage::Authed { session_id, .. } = &st.stage {
            let _ = self.db.revoke_session(*session_id).await;
            self.go_offline(conn_id).await;
            st.stage = Stage::Anon;
        }
        send(tx, ServerMsg::Pong);
    }

    async fn enroll_begin(&self, tx: &Outbox, st: &ConnState) {
        let Some(user) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let handle = match self.db.profile_by_id(user).await {
            Ok(Some(p)) => p.handle,
            _ => return err(tx, ErrorCode::Internal, "profil"),
        };
        let setup = totp::generate(&self.issuer, &handle);
        let enc = match secretbox::seal(&self.key, setup.secret_b32.as_bytes()) {
            Ok(e) => e,
            Err(_) => return err(tx, ErrorCode::Internal, "chiffrement du secret"),
        };
        if self.db.set_totp(user, enc, false).await.is_err() {
            return err(tx, ErrorCode::Internal, "base de données");
        }
        send(
            tx,
            ServerMsg::TotpEnrollChallenge {
                secret_b32: setup.secret_b32,
                uri: setup.uri,
            },
        );
    }

    async fn enroll_confirm(&self, tx: &Outbox, st: &ConnState, code: String) {
        let Some(user) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let enc = match self.db.get_totp(user).await {
            Ok(Some((enc, _))) => enc,
            _ => return err(tx, ErrorCode::Internal, "aucune inscription TOTP en cours"),
        };
        let Some(secret_b32) = open_secret(&self.key, &enc) else {
            return err(tx, ErrorCode::Internal, "secret TOTP");
        };
        if !totp::verify(&secret_b32, &code).unwrap_or(false) {
            return err(tx, ErrorCode::InvalidTotp, "code invalide");
        }
        let codes = recovery::generate_codes(recovery::DEFAULT_COUNT);
        let hashes = codes.iter().map(|c| recovery::hash_code(c)).collect();
        if self.db.set_totp(user, enc, true).await.is_err()
            || self.db.set_recovery_codes(user, hashes).await.is_err()
        {
            return err(tx, ErrorCode::Internal, "base de données");
        }
        send(
            tx,
            ServerMsg::TotpEnrolled {
                recovery_codes: codes,
            },
        );
    }

    async fn search(&self, tx: &Outbox, st: &ConnState, handle: String) {
        if authed(st).is_none() {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        }
        match self.db.profile_by_handle(handle.clone()).await {
            Ok(Some(user)) => send(tx, ServerMsg::UserFound { user }),
            Ok(None) => send(tx, ServerMsg::UserNotFound { handle }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn open_dm(&self, tx: &Outbox, st: &ConnState, other: UserId) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        if other == me {
            return err(
                tx,
                ErrorCode::Protocol,
                "impossible d'ouvrir un DM avec soi-même",
            );
        }
        let participant = match self.db.profile_by_id(other).await {
            Ok(Some(p)) => p,
            Ok(None) => return err(tx, ErrorCode::NotFound, "utilisateur inconnu"),
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        };
        match self.db.open_dm_1to1(me, other).await {
            Ok((dm, _)) => send(tx, ServerMsg::DmOpened { dm, participant }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn create_group(
        &self,
        tx: &Outbox,
        st: &ConnState,
        name: Option<String>,
        members: Vec<UserId>,
    ) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        // Normalize the name (empty → none).
        let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        if name.as_ref().is_some_and(|n| n.chars().count() > 100) {
            return err(tx, ErrorCode::Protocol, "nom de groupe invalide");
        }
        // Dedupe the member set and drop the caller (added below).
        let mut others: Vec<UserId> = Vec::new();
        for m in members {
            if m != me && !others.contains(&m) {
                others.push(m);
            }
        }
        if others.is_empty() {
            return err(
                tx,
                ErrorCode::Protocol,
                "un groupe nécessite au moins un autre membre",
            );
        }
        if others.len() > MAX_GROUP_MEMBERS {
            return err(tx, ErrorCode::Protocol, "groupe trop grand");
        }
        // Every named member must exist.
        for &m in &others {
            match self.db.profile_by_id(m).await {
                Ok(Some(_)) => {}
                Ok(None) => return err(tx, ErrorCode::NotFound, "membre inconnu"),
                Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
            }
        }
        let mut participants_ids = others.clone();
        participants_ids.push(me);
        let dm = match self
            .db
            .create_group_dm(name.clone(), participants_ids)
            .await
        {
            Ok(d) => d,
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        };
        let participants = match self.db.dm_participant_profiles(dm).await {
            Ok(p) => p,
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        };
        let event = ServerMsg::GroupCreated {
            dm,
            name,
            participants,
        };
        // Confirm to the creator, and push to every other participant online.
        send(tx, event.clone());
        for u in others {
            self.hub.send_to_user(u, &event);
        }
    }

    async fn send_message(
        &self,
        tx: &Outbox,
        st: &ConnState,
        target: MessageTarget,
        body: String,
        attachments: Vec<Attachment>,
        _nonce: u64,
    ) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let has_attachments = !attachments.is_empty();
        if attachments.len() > MAX_ATTACHMENTS {
            return err(tx, ErrorCode::Protocol, "trop de pièces jointes");
        }
        if body.len() > MAX_BODY {
            return err(tx, ErrorCode::Protocol, "message trop long");
        }
        if !has_attachments && body.trim().is_empty() {
            return err(tx, ErrorCode::Protocol, "message vide");
        }
        // Authorize and resolve the delivery set, server-side.
        let recipients = match self.authorize_post(tx, me, target, has_attachments).await {
            Some(r) => r,
            None => return, // authorize_post already replied with the error
        };
        // Verify every attachment: this connection must have unlocked it (upload
        // or possession proof), and the bytes must be in the store. The size is
        // taken from the store (authoritative), name/mime are advisory.
        let mut verified = Vec::with_capacity(attachments.len());
        for a in attachments {
            if !st.unlocked.contains(&a.hash) {
                return err(tx, ErrorCode::Protocol, "pièce jointe non téléversée");
            }
            let size = match self.store.size(&a.hash) {
                Ok(s) => s,
                Err(_) => return err(tx, ErrorCode::Protocol, "pièce jointe absente"),
            };
            verified.push(Attachment {
                hash: a.hash,
                name: clip(a.name, MAX_NAME),
                mime: clip(a.mime, MAX_MIME),
                size,
            });
        }
        let mut msg = match self.db.insert_message(target, me, body, now_ms()).await {
            Ok(m) => m,
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        };
        for a in &verified {
            if self.db.attach_to_message(msg.id, a.clone()).await.is_err() {
                return err(tx, ErrorCode::Internal, "base de données");
            }
        }
        msg.attachments = verified;
        let out = ServerMsg::Message { msg };
        for u in recipients {
            self.hub.send_to_user(u, &out);
        }
    }

    /// Check that `me` may post to `target` (and, if `has_attachments`, may
    /// attach files there) and return the user ids to deliver to (participants
    /// for a DM, members for a channel). Replies with the appropriate error and
    /// returns `None` if not allowed.
    async fn authorize_post(
        &self,
        tx: &Outbox,
        me: UserId,
        target: MessageTarget,
        has_attachments: bool,
    ) -> Option<Vec<UserId>> {
        match target {
            MessageTarget::Dm(dm) => match self.db.is_participant(dm, me).await {
                Ok(true) => self.db.dm_participants(dm).await.ok(),
                Ok(false) => {
                    err(tx, ErrorCode::NotFound, "conversation inconnue");
                    None
                }
                Err(_) => {
                    err(tx, ErrorCode::Internal, "base de données");
                    None
                }
            },
            MessageTarget::Channel(ch) => {
                let server = match self.db.channel(ch).await {
                    Ok(Some(c)) => c.server,
                    Ok(None) => {
                        err(tx, ErrorCode::NotFound, "salon inconnu");
                        return None;
                    }
                    Err(_) => {
                        err(tx, ErrorCode::Internal, "base de données");
                        return None;
                    }
                };
                let mut needed = Permissions::SEND_MESSAGES;
                if has_attachments {
                    needed = needed.union(Permissions::ATTACH_FILES);
                }
                // Authorise per-channel (overrides included), not just server-wide.
                match self.effective_in_channel(ch, me).await {
                    Some(p) if p.allows(needed) => {}
                    Some(_) => {
                        err(tx, ErrorCode::Forbidden, "permission refusée");
                        return None;
                    }
                    None => {
                        err(tx, ErrorCode::Forbidden, "non membre de ce serveur");
                        return None;
                    }
                }
                self.db.server_member_ids(server).await.ok()
            }
        }
    }

    // --- Attachments: the content-addressed handshake (M3) ---------------

    /// Offer a blob by content hash. If stored already, reply with a possession
    /// challenge (dedup must not be an existence oracle, §3); otherwise ask for
    /// an upload.
    async fn attach_offer(
        &self,
        tx: &Outbox,
        st: &mut ConnState,
        hash: String,
        size: u64,
        _mime: String,
        _name: String,
    ) {
        if authed(st).is_none() {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        }
        if !is_hex_hash(&hash) {
            return err(tx, ErrorCode::Protocol, "hash invalide");
        }
        if size > MAX_ATTACH_BYTES {
            return err(tx, ErrorCode::Protocol, "fichier trop volumineux");
        }
        if self.store.exists(&hash) {
            match self.store.issue_challenge(&hash) {
                Ok(ch) => {
                    st.challenges.insert(hash.clone(), ch);
                    send(
                        tx,
                        ServerMsg::AttachChallenge {
                            hash,
                            offset: ch.offset,
                            len: ch.len,
                        },
                    );
                }
                Err(_) => err(tx, ErrorCode::Internal, "stockage"),
            }
        } else {
            send(tx, ServerMsg::AttachNeedUpload { hash });
        }
    }

    /// Answer a possession challenge. On success the blob is unlocked for this
    /// connection and may be referenced in a message.
    async fn attach_proof(&self, tx: &Outbox, st: &mut ConnState, hash: String, window: Vec<u8>) {
        if authed(st).is_none() {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        }
        let Some(ch) = st.challenges.get(&hash).copied() else {
            return err(tx, ErrorCode::Protocol, "aucun défi en cours");
        };
        st.challenges.remove(&hash);
        if self.store.verify_possession(&hash, ch, &window) {
            st.unlocked.insert(hash.clone());
            send(tx, ServerMsg::AttachReady { hash });
        } else {
            err(tx, ErrorCode::Forbidden, "preuve de possession invalide");
        }
    }

    /// Upload a blob's full content. The store verifies the bytes hash to
    /// `hash`; on success the blob is unlocked for this connection.
    async fn attach_upload(&self, tx: &Outbox, st: &mut ConnState, hash: String, bytes: Vec<u8>) {
        if authed(st).is_none() {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        }
        if bytes.len() as u64 > MAX_ATTACH_BYTES {
            return err(tx, ErrorCode::Protocol, "fichier trop volumineux");
        }
        let store = self.store.clone();
        let h = hash.clone();
        // Potentially large write: keep it off the async executor.
        let result = tokio::task::spawn_blocking(move || store.write(&h, &bytes)).await;
        match result {
            Ok(Ok(())) => {
                st.unlocked.insert(hash.clone());
                send(tx, ServerMsg::AttachReady { hash });
            }
            Ok(Err(ova_store::StoreError::HashMismatch { .. })) => {
                err(
                    tx,
                    ErrorCode::Protocol,
                    "le contenu ne correspond pas au hash",
                );
            }
            Ok(Err(ova_store::StoreError::InvalidHash(_))) => {
                err(tx, ErrorCode::Protocol, "hash invalide");
            }
            _ => err(tx, ErrorCode::Internal, "stockage"),
        }
    }

    /// Garbage-collect orphan blobs: delete every stored blob with no live
    /// reference (`refcount > 0`) in the database. Returns how many were
    /// removed. The database refcount is authoritative (ADR-0023).
    ///
    /// # Errors
    /// On a database or store failure.
    pub async fn sweep_blobs(&self) -> Result<usize, crate::error::ServerError> {
        let live: HashSet<String> = self.db.live_blob_hashes().await?.into_iter().collect();
        let store = self.store.clone();
        let removed = tokio::task::spawn_blocking(move || store.sweep(&live))
            .await
            .map_err(|e| crate::error::ServerError::Other(e.to_string()))??;
        Ok(removed)
    }

    async fn history(
        &self,
        tx: &Outbox,
        st: &ConnState,
        target: MessageTarget,
        before: Option<MessageId>,
        limit: u16,
    ) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let allowed = match target {
            MessageTarget::Dm(dm) => self.db.is_participant(dm, me).await.unwrap_or(false),
            MessageTarget::Channel(ch) => match self.db.channel(ch).await {
                Ok(Some(c)) => self
                    .effective(c.server, me)
                    .await
                    .is_some_and(|p| p.allows(Permissions::VIEW_CHANNEL)),
                _ => false,
            },
        };
        if !allowed {
            return err(tx, ErrorCode::NotFound, "conversation inconnue");
        }
        match self.db.history(target, before, limit).await {
            Ok((messages, more)) => send(
                tx,
                ServerMsg::HistoryPage {
                    target,
                    messages,
                    more,
                },
            ),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    // --- Servers / channels / roles (M3) ---------------------------------

    /// A member's effective permissions in a server (`None` if not a member).
    async fn effective(&self, server: ServerId, user: UserId) -> Option<Permissions> {
        self.db
            .effective_permissions(server, user)
            .await
            .ok()
            .flatten()
    }

    /// `user`'s **channel-scoped** permissions (role union with the channel's
    /// overrides applied, ADR-0031). `None` if the channel is unknown or `user`
    /// is not a member of its server.
    async fn effective_in_channel(&self, channel: ChannelId, user: UserId) -> Option<Permissions> {
        self.db
            .effective_in_channel(channel, user)
            .await
            .ok()
            .flatten()
    }

    /// Require `needed` of `user` in `server`; on failure reply `Forbidden` and
    /// return `false`.
    async fn require_perm(
        &self,
        tx: &Outbox,
        server: ServerId,
        user: UserId,
        needed: Permissions,
    ) -> bool {
        match self.effective(server, user).await {
            Some(p) if p.allows(needed) => true,
            Some(_) => {
                err(tx, ErrorCode::Forbidden, "permission refusée");
                false
            }
            None => {
                err(tx, ErrorCode::Forbidden, "non membre de ce serveur");
                false
            }
        }
    }

    async fn list_servers(&self, tx: &Outbox, st: &ConnState) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        match self.db.list_servers(me).await {
            Ok(servers) => send(tx, ServerMsg::ServerList { servers }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn create_server(&self, tx: &Outbox, st: &ConnState, name: String) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 100 {
            return err(tx, ErrorCode::Protocol, "nom de serveur invalide");
        }
        match self.db.create_server(me, name, now_ms()).await {
            Ok((server, _general)) => send(tx, ServerMsg::ServerCreated { server }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn create_channel(
        &self,
        tx: &Outbox,
        st: &ConnState,
        server: ServerId,
        kind: ChannelKind,
        name: String,
        topic: String,
    ) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        if !self
            .require_perm(tx, server, me, Permissions::MANAGE_CHANNELS)
            .await
        {
            return;
        }
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 100 {
            return err(tx, ErrorCode::Protocol, "nom de salon invalide");
        }
        match self.db.create_channel(server, kind, name, topic).await {
            Ok(channel) => send(tx, ServerMsg::ChannelCreated { channel }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn list_channels(&self, tx: &Outbox, st: &ConnState, server: ServerId) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        if self.effective(server, me).await.is_none() {
            return err(tx, ErrorCode::Forbidden, "non membre de ce serveur");
        }
        match self.db.list_channels(server).await {
            Ok(channels) => send(tx, ServerMsg::ChannelList { server, channels }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn create_role(
        &self,
        tx: &Outbox,
        st: &ConnState,
        server: ServerId,
        name: String,
        color: u32,
        permissions: Permissions,
    ) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let Some(mine) = self.effective(server, me).await else {
            return err(tx, ErrorCode::Forbidden, "non membre de ce serveur");
        };
        if !mine.allows(Permissions::MANAGE_ROLES) {
            return err(tx, ErrorCode::Forbidden, "permission refusée");
        }
        // No privilege escalation: you cannot grant permissions you lack.
        if !mine.allows(permissions) {
            return err(
                tx,
                ErrorCode::Forbidden,
                "impossible d'accorder des permissions que vous n'avez pas",
            );
        }
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 100 {
            return err(tx, ErrorCode::Protocol, "nom de rôle invalide");
        }
        match self.db.create_role(server, name, color, permissions).await {
            Ok(role) => send(tx, ServerMsg::RoleCreated { role }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn list_roles(&self, tx: &Outbox, st: &ConnState, server: ServerId) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        if self.effective(server, me).await.is_none() {
            return err(tx, ErrorCode::Forbidden, "non membre de ce serveur");
        }
        match self.db.list_roles(server).await {
            Ok(roles) => send(tx, ServerMsg::RoleList { server, roles }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn assign_role(
        &self,
        tx: &Outbox,
        st: &ConnState,
        server: ServerId,
        member: UserId,
        role: RoleId,
    ) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let Some(mine) = self.effective(server, me).await else {
            return err(tx, ErrorCode::Forbidden, "non membre de ce serveur");
        };
        if !mine.allows(Permissions::MANAGE_ROLES) {
            return err(tx, ErrorCode::Forbidden, "permission refusée");
        }
        let roles = match self.db.list_roles(server).await {
            Ok(r) => r,
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        };
        let Some(target_role) = roles.into_iter().find(|r| r.id == role) else {
            return err(tx, ErrorCode::NotFound, "rôle inconnu");
        };
        // No privilege escalation: you cannot hand out a role above your own grant.
        if !mine.allows(target_role.permissions) {
            return err(tx, ErrorCode::Forbidden, "impossible d'accorder ce rôle");
        }
        match self.db.assign_role(server, member, role).await {
            Ok(true) => send(
                tx,
                ServerMsg::RoleAssigned {
                    server,
                    member,
                    role,
                },
            ),
            Ok(false) => err(tx, ErrorCode::NotFound, "membre ou rôle inconnu"),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn list_members(&self, tx: &Outbox, st: &ConnState, server: ServerId) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        if self.effective(server, me).await.is_none() {
            return err(tx, ErrorCode::Forbidden, "non membre de ce serveur");
        }
        match self.db.list_members(server).await {
            Ok(members) => send(tx, ServerMsg::MemberList { server, members }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn create_invite(&self, tx: &Outbox, st: &ConnState, server: ServerId) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        if !self
            .require_perm(tx, server, me, Permissions::MANAGE_SERVER)
            .await
        {
            return;
        }
        let code = token::generate_token()[..12].to_string();
        match self.db.create_invite(server, code.clone(), now_ms()).await {
            Ok(()) => send(tx, ServerMsg::InviteCreated { server, code }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    async fn join_invite(&self, tx: &Outbox, st: &ConnState, code: String) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let server = match self.db.invite_server(code).await {
            Ok(Some(s)) => s,
            Ok(None) => return err(tx, ErrorCode::NotFound, "invitation invalide"),
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        };
        if self.db.add_member(server, me, now_ms()).await.is_err() {
            return err(tx, ErrorCode::Internal, "base de données");
        }
        match self.db.server_summary(server).await {
            Ok(Some(server)) => send(tx, ServerMsg::JoinedServer { server }),
            _ => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    // --- Voice channels / SFU (M5) ---------------------------------------

    async fn join_voice(&self, conn: ConnId, tx: &Outbox, st: &ConnState, channel: ChannelId) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let c = match self.db.channel(channel).await {
            Ok(Some(c)) => c,
            Ok(None) => return err(tx, ErrorCode::NotFound, "salon inconnu"),
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        };
        if c.kind != ChannelKind::Voice {
            return err(tx, ErrorCode::Protocol, "pas un salon vocal");
        }
        let Some(perms) = self.effective_in_channel(channel, me).await else {
            return err(tx, ErrorCode::Forbidden, "non membre de ce serveur");
        };
        if !perms.allows(Permissions::CONNECT) {
            return err(tx, ErrorCode::Forbidden, "permission refusée");
        }
        // Resolve SPEAK/VIDEO once here (channel-scoped); the relay caches them.
        let can_speak = perms.allows(Permissions::SPEAK);
        let can_video = perms.allows(Permissions::VIDEO);
        self.voice.join(conn, me, channel, can_speak, can_video);
        self.notify_voice(channel);
    }

    async fn leave_voice(&self, conn: ConnId, tx: &Outbox, _st: &ConnState) {
        if let Some(channel) = self.leave_voice_conn(conn) {
            send(tx, ServerMsg::VoiceLeft { channel });
        }
    }

    async fn set_mute(&self, conn: ConnId, tx: &Outbox, _st: &ConnState, muted: bool) {
        match self.voice.set_muted(conn, muted) {
            Some(channel) => self.notify_voice(channel),
            None => err(tx, ErrorCode::Protocol, "pas dans un salon vocal"),
        }
    }

    async fn set_video(
        &self,
        conn: ConnId,
        tx: &Outbox,
        _st: &ConnState,
        source: VideoSource,
        on: bool,
    ) {
        match self.voice.set_video(conn, source, on) {
            Some(channel) => self.notify_voice(channel),
            // `set_video` returns `None` both when not seated and when the seat
            // lacks the `VIDEO` permission — distinguish for a useful error.
            None if self.voice.channel_of(conn).is_some() => {
                err(tx, ErrorCode::Forbidden, "permission vidéo refusée");
            }
            None => err(tx, ErrorCode::Protocol, "pas dans un salon vocal"),
        }
    }

    // --- Channel permission overrides (M7) -------------------------------

    async fn set_channel_permissions(
        &self,
        tx: &Outbox,
        st: &ConnState,
        channel: ChannelId,
        target: OverrideTarget,
        allow: Permissions,
        deny: Permissions,
    ) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        let Some(mine) = self.channel_admin_perms(tx, channel, me).await else {
            return;
        };
        // Anti-escalation: you may only grant/deny bits you yourself hold
        // (ADMINISTRATOR satisfies any, via `allows`).
        if !mine.allows(allow.union(deny)) {
            return err(
                tx,
                ErrorCode::Forbidden,
                "permissions au-delà des vôtres refusées",
            );
        }
        // A bit cannot be both allowed and denied (allow would win anyway).
        let deny = deny.difference(allow);
        if self
            .db
            .set_channel_override(channel, target, allow, deny)
            .await
            .is_err()
        {
            return err(tx, ErrorCode::Internal, "base de données");
        }
        self.push_channel_overrides(tx, channel).await;
    }

    async fn clear_channel_permissions(
        &self,
        tx: &Outbox,
        st: &ConnState,
        channel: ChannelId,
        target: OverrideTarget,
    ) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        if self.channel_admin_perms(tx, channel, me).await.is_none() {
            return;
        }
        if self
            .db
            .clear_channel_override(channel, target)
            .await
            .is_err()
        {
            return err(tx, ErrorCode::Internal, "base de données");
        }
        self.push_channel_overrides(tx, channel).await;
    }

    async fn list_channel_permissions(&self, tx: &Outbox, st: &ConnState, channel: ChannelId) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        if self.channel_admin_perms(tx, channel, me).await.is_none() {
            return;
        }
        self.push_channel_overrides(tx, channel).await;
    }

    /// Verify `user` exists as a member and holds `MANAGE_ROLES` in `channel`,
    /// returning their channel-scoped permissions. Replies with the right error
    /// and returns `None` otherwise.
    async fn channel_admin_perms(
        &self,
        tx: &Outbox,
        channel: ChannelId,
        user: UserId,
    ) -> Option<Permissions> {
        match self.db.channel(channel).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                err(tx, ErrorCode::NotFound, "salon inconnu");
                return None;
            }
            Err(_) => {
                err(tx, ErrorCode::Internal, "base de données");
                return None;
            }
        }
        match self.effective_in_channel(channel, user).await {
            Some(p) if p.allows(Permissions::MANAGE_ROLES) => Some(p),
            Some(_) => {
                err(tx, ErrorCode::Forbidden, "permission refusée");
                None
            }
            None => {
                err(tx, ErrorCode::Forbidden, "non membre de ce serveur");
                None
            }
        }
    }

    /// Send a channel's current overrides to `tx`.
    async fn push_channel_overrides(&self, tx: &Outbox, channel: ChannelId) {
        match self.db.list_channel_overrides(channel).await {
            Ok(overrides) => send(tx, ServerMsg::ChannelPermissions { channel, overrides }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
        }
    }

    /// Remove `conn` from its voice channel and tell the remaining members.
    /// Returns the channel it was in, if any.
    fn leave_voice_conn(&self, conn: ConnId) -> Option<ChannelId> {
        let channel = self.voice.leave(conn)?;
        self.notify_voice(channel);
        Some(channel)
    }

    /// Push the current roster of `channel` to every member (control plane).
    fn notify_voice(&self, channel: ChannelId) {
        let participants = self.voice.participants(channel);
        for user in self.voice.member_users(channel) {
            self.hub.send_to_user(
                user,
                &ServerMsg::VoiceState {
                    channel,
                    participants: participants.clone(),
                },
            );
        }
    }

    async fn finish_login(
        &self,
        conn_id: ConnId,
        tx: &Outbox,
        st: &mut ConnState,
        profile: UserProfile,
    ) {
        let tok = token::generate_token();
        let session_id = match self
            .db
            .create_session(
                profile.id,
                token::hash_token(&tok),
                DEVICE.to_string(),
                now_ms(),
            )
            .await
        {
            Ok(id) => id,
            Err(_) => return err(tx, ErrorCode::Internal, "création de session"),
        };
        let user = profile.id;
        st.stage = Stage::Authed { user, session_id };
        st.fails = 0;
        send(
            tx,
            ServerMsg::LoginOk {
                session: SessionGrant {
                    token: tok,
                    user: profile,
                },
            },
        );
        self.go_online(conn_id, user, tx).await;
    }

    /// Decrypt a user's stored TOTP secret to its base32 form.
    async fn totp_secret(&self, user: UserId) -> Option<String> {
        let enc = self.db.get_totp(user).await.ok()??.0;
        open_secret(&self.key, &enc)
    }

    async fn go_online(&self, conn_id: ConnId, user: UserId, tx: &Outbox) {
        let was_offline = self.hub.register(conn_id, user, tx.clone());
        let Ok(peers) = self.db.dm_peers(user).await else {
            return;
        };
        for &p in &peers {
            if self.hub.is_online(p) {
                send(
                    tx,
                    ServerMsg::Presence {
                        user: p,
                        presence: Presence::Online,
                    },
                );
            }
        }
        if was_offline {
            let announce = ServerMsg::Presence {
                user,
                presence: Presence::Online,
            };
            for &p in &peers {
                self.hub.send_to_user(p, &announce);
            }
        }
    }

    async fn go_offline(&self, conn_id: ConnId) {
        let Some((user, now_offline)) = self.hub.unregister(conn_id) else {
            return;
        };
        if !now_offline {
            return;
        }
        if let Ok(peers) = self.db.dm_peers(user).await {
            let announce = ServerMsg::Presence {
                user,
                presence: Presence::Offline,
            };
            for p in peers {
                self.hub.send_to_user(p, &announce);
            }
        }
    }
}

/// The authenticated user id, if the connection is authenticated.
fn authed(st: &ConnState) -> Option<UserId> {
    match &st.stage {
        Stage::Authed { user, .. } => Some(*user),
        _ => None,
    }
}

/// Decrypt and stringify a sealed TOTP secret.
fn open_secret(key: &SecretKey, enc: &[u8]) -> Option<String> {
    secretbox::open(key, enc)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
}

/// Enqueue a reply to this connection (drops silently on a full outbox).
fn send(tx: &Outbox, msg: ServerMsg) {
    let _ = tx.try_send(msg);
}

/// Enqueue an error reply.
fn err(tx: &Outbox, code: ErrorCode, detail: &str) {
    send(
        tx,
        ServerMsg::Error {
            code,
            detail: detail.to_string(),
        },
    );
}

/// Whether `s` is a 64-char lowercase-or-upper hex string (a BLAKE3 key).
fn is_hex_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Truncate `s` to at most `max` characters (not bytes).
fn clip(s: String, max: usize) -> String {
    if s.chars().count() <= max {
        s
    } else {
        s.chars().take(max).collect()
    }
}

/// Hash a password on a blocking thread (Argon2id is CPU-bound).
async fn hash_pw(pw: String) -> Result<String, ova_auth::AuthError> {
    tokio::task::spawn_blocking(move || password::hash_password(&pw))
        .await
        .expect("hash task panicked")
}

/// Verify a password on a blocking thread.
async fn verify_pw(pw: String, phc: String) -> bool {
    tokio::task::spawn_blocking(move || password::verify_password(&pw, &phc).unwrap_or(false))
        .await
        .unwrap_or(false)
}
