//! The authoritative request handlers.
//!
//! One [`Service`] (cheap to clone — all shared state is behind `Arc`) is shared
//! by every connection. Each connection keeps a small [`ConnState`] (its auth
//! stage and failed-attempt counter); [`Service::handle`] processes one
//! [`ClientMsg`] against it, replying through the connection's outbox and
//! pushing deliveries to other users through the [`Hub`]. Every decision —
//! credentials, 2FA, DM membership — is made here, server-side; the client is
//! never trusted.

use std::sync::Arc;

use ova_auth::policy;
use ova_auth::{password, recovery, secretbox, token, totp, SecretKey};
use ova_proto::{
    ClientMsg, DmId, ErrorCode, MessageId, Presence, ServerMsg, SessionGrant, UserId, UserProfile,
};

use crate::db::{CreateUser, Db};
use crate::hub::{ConnId, Hub, Outbox};
use crate::mailer::Mailer;
use crate::now_ms;

/// Fail-closed limits.
const MAX_FAILS: u32 = 8;
const MAX_BODY: usize = 4000;
const DEVICE: &str = "ova-tui";

/// Shared, cheaply-cloneable server service.
#[derive(Clone)]
pub struct Service {
    db: Db,
    hub: Arc<Hub>,
    mailer: Arc<dyn Mailer>,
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
}

impl ConnState {
    /// A fresh, anonymous connection.
    #[must_use]
    pub fn new() -> Self {
        Self {
            stage: Stage::Anon,
            fails: 0,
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
        key: SecretKey,
        issuer: impl Into<Arc<str>>,
        require_verification: bool,
    ) -> Self {
        Self {
            db,
            hub,
            mailer,
            key: Arc::new(key),
            issuer: issuer.into(),
            require_verification,
        }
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
            ClientMsg::SendMessage { dm, body, nonce } => {
                self.send_message(tx, st, dm, body, nonce).await;
            }
            ClientMsg::History { dm, before, limit } => {
                self.history(tx, st, dm, before, limit).await;
            }
        }
    }

    /// Clean up a dropped connection (presence off).
    pub async fn disconnect(&self, conn_id: ConnId) {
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

    async fn send_message(&self, tx: &Outbox, st: &ConnState, dm: DmId, body: String, _nonce: u64) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        if body.trim().is_empty() || body.len() > MAX_BODY {
            return err(tx, ErrorCode::Protocol, "message vide ou trop long");
        }
        match self.db.is_participant(dm, me).await {
            Ok(true) => {}
            Ok(false) => return err(tx, ErrorCode::NotFound, "conversation inconnue"),
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        }
        let msg = match self.db.insert_message(dm, me, body, now_ms()).await {
            Ok(m) => m,
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        };
        if let Ok(participants) = self.db.dm_participants(dm).await {
            let out = ServerMsg::Message { dm, msg };
            for p in participants {
                self.hub.send_to_user(p, &out);
            }
        }
    }

    async fn history(
        &self,
        tx: &Outbox,
        st: &ConnState,
        dm: DmId,
        before: Option<MessageId>,
        limit: u16,
    ) {
        let Some(me) = authed(st) else {
            return err(tx, ErrorCode::NotAuthenticated, "non authentifié");
        };
        match self.db.is_participant(dm, me).await {
            Ok(true) => {}
            Ok(false) => return err(tx, ErrorCode::NotFound, "conversation inconnue"),
            Err(_) => return err(tx, ErrorCode::Internal, "base de données"),
        }
        match self.db.history(dm, before, limit).await {
            Ok((messages, more)) => send(tx, ServerMsg::HistoryPage { dm, messages, more }),
            Err(_) => err(tx, ErrorCode::Internal, "base de données"),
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
