//! Accounts: registration, login, second factor, sessions, profile.
//!
//! Before login, answers are the same whether or not an address is registered
//! (when the server verifies addresses): the person who owns it learns the truth
//! by mail, anyone else learns nothing.

use std::collections::{BTreeSet, HashSet};

use ova_auth::{password, policy, recovery, secretbox, token, totp, AuthError, SecretKey};
use ova_proto::{
    CallInfo, ChannelKind, ErrorCode, MessageTarget, Secret, ServerMsg, SessionGrant, SessionId,
    UserId, UserProfile,
};

use super::{
    fail, internal, limited, Caller, ConnState, Fail, Reply, Service, Stage, HASH_PATIENCE,
};
use crate::db::{CodePurpose, CreateUser};
use crate::mail::{Mail, MailKind};
use crate::now_ms;
use crate::text::clean_line;

/// How long an e-mailed code works.
pub(super) const CODE_LIFETIME_MS: i64 = 30 * 60 * 1000;

/// How long a second-factor enrolment may take.
const ENROLMENT_LIFETIME_MS: i64 = 15 * 60 * 1000;

/// Longest display name.
pub(super) const MAX_NAME: usize = 40;

/// Recovery codes handed out with the second factor.
const RECOVERY_CODES: usize = 10;

/// The stored form of an e-mailed code: useless without the server's key, and
/// only valid for one user and purpose.
pub(crate) fn code_tag(key: &SecretKey, user: UserId, purpose: CodePurpose, code: &str) -> String {
    let data = format!("{user}:{}", recovery::normalize(code));
    key.tag(purpose.label(), data.as_bytes())
}

fn normal_email(email: &str) -> String {
    email.trim().to_lowercase()
}

fn unix_secs() -> u64 {
    u64::try_from(now_ms() / 1000).unwrap_or(0)
}

fn bad_code() -> Fail {
    fail(ErrorCode::InvalidCode, "code incorrect ou expiré")
}

impl Service {
    /// Run a password computation, a few at a time.
    async fn hashing<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, Fail> {
        let turn = tokio::time::timeout(HASH_PATIENCE, self.hashing.acquire()).await;
        let Ok(Ok(_permit)) = turn else {
            return Err(fail(
                ErrorCode::RateLimited,
                "le serveur est très sollicité : réessayez dans un instant",
            ));
        };
        tokio::task::spawn_blocking(work)
            .await
            .map_err(|e| internal("calcul de mot de passe", &e))
    }

    async fn hash(&self, plain: Secret) -> Result<String, Fail> {
        self.hashing(move || password::hash_password(plain.expose()))
            .await?
            .map_err(Fail::from)
    }

    /// Check a logged-in user's password before a sensitive change.
    async fn confirm_password(&self, user: UserId, plain: Secret) -> Result<(), Fail> {
        limited(self.limits.confirm.check(&user))?;
        let phc = self.db.password_phc(user).await?.unwrap_or_default();
        let good = self
            .hashing(move || password::verify_password(plain.expose(), &phc))
            .await??;
        if good {
            self.limits.confirm.succeed(&user);
            Ok(())
        } else {
            self.limits.confirm.fail(&user);
            Err(fail(ErrorCode::BadCredentials, "mot de passe incorrect"))
        }
    }

    // --- Registration ----------------------------------------------------

    pub(super) async fn register(
        &self,
        st: &ConnState,
        email: &str,
        handle: String,
        display_name: &str,
        plain: Secret,
    ) -> Reply {
        if !self.settings.open_registration {
            return Err(fail(
                ErrorCode::Disabled,
                "ce serveur n'accepte pas de nouveaux comptes",
            ));
        }
        let email = normal_email(email);
        let handle = handle.trim().trim_start_matches('@').to_lowercase();
        policy::validate_email(&email)?;
        policy::validate_handle(&handle)?;
        policy::validate_password(plain.expose())?;
        let name = clean_line(display_name, MAX_NAME)
            .ok_or_else(|| fail(ErrorCode::Invalid, "nom affiché trop long"))?;
        let name = if name.is_empty() {
            handle.clone()
        } else {
            name
        };
        limited(self.limits.register.take(&st.network))?;

        let phc = self.hash(plain).await?;
        let verify = self.settings.require_email;
        let created = self
            .db
            .create_user(email.clone(), handle, name, phc, verify, now_ms())
            .await?;
        match created {
            CreateUser::Ok(_) if verify => {
                self.mail_code(email, CodePurpose::VerifyEmail).await?;
            }
            CreateUser::Ok(_) => {}
            CreateUser::HandleTaken => {
                return Err(fail(
                    ErrorCode::HandleTaken,
                    "cet identifiant est déjà pris",
                ))
            }
            CreateUser::EmailTaken if verify => {
                // Only the owner of the address may know.
                if self.limits.mail_address.take(&email).is_ok() {
                    self.mailer.send(Mail {
                        to: email,
                        kind: MailKind::AlreadyRegistered,
                    });
                }
            }
            CreateUser::EmailTaken => {
                return Err(fail(
                    ErrorCode::EmailTaken,
                    "cette adresse a déjà un compte",
                ))
            }
        }
        Ok(ServerMsg::Registered {
            needs_email_verification: verify,
        })
    }

    /// Mail a fresh code for the account at `email`, if there is one and it
    /// needs it.
    async fn mail_code(&self, email: String, purpose: CodePurpose) -> Result<(), Fail> {
        if self.limits.mail_address.take(&email).is_err() {
            return Ok(()); // it just received several
        }
        let Some(row) = self.db.auth_by_email(email.clone()).await? else {
            return Ok(());
        };
        if purpose == CodePurpose::VerifyEmail && row.email_verified {
            return Ok(());
        }
        let user = row.profile.id;
        let code = recovery::short_code();
        let tag = code_tag(&self.key, user, purpose, &code);
        self.db.put_email_code(user, purpose, tag, now_ms()).await?;
        let handle = row.profile.handle;
        self.mailer.send(Mail {
            to: email,
            kind: match purpose {
                CodePurpose::VerifyEmail => MailKind::VerifyEmail { handle, code },
                CodePurpose::ResetPassword => MailKind::ResetPassword { handle, code },
            },
        });
        Ok(())
    }

    /// Mail a code if the account exists, giving nothing away — not even through
    /// the time it takes.
    fn mail_code_discreetly(&self, st: &ConnState, email: &str, purpose: CodePurpose) -> Reply {
        limited(self.limits.mail_network.take(&st.network))?;
        let (service, email) = (self.clone(), normal_email(email));
        tokio::spawn(async move {
            // Failures are logged where they happen.
            let _ = service.mail_code(email, purpose).await;
        });
        Ok(ServerMsg::Done)
    }

    pub(super) async fn resend_verification(&self, st: &ConnState, email: &str) -> Reply {
        self.mail_code_discreetly(st, email, CodePurpose::VerifyEmail)
    }

    pub(super) async fn request_password_reset(&self, st: &ConnState, email: &str) -> Reply {
        self.mail_code_discreetly(st, email, CodePurpose::ResetPassword)
    }

    /// Spend an e-mailed code. Returns whose it was.
    async fn take_code(
        &self,
        st: &ConnState,
        email: &str,
        purpose: CodePurpose,
        code: &Secret,
    ) -> Result<(String, UserId), Fail> {
        limited(self.limits.login_network.check(&st.network))?;
        let email = normal_email(email);
        if let Some(row) = self.db.auth_by_email(email.clone()).await? {
            let user = row.profile.id;
            let tag = code_tag(&self.key, user, purpose, code.expose());
            let oldest = now_ms() - CODE_LIFETIME_MS;
            if self.db.take_email_code(user, purpose, tag, oldest).await? {
                return Ok((email, user));
            }
        }
        self.limits.login_network.fail(&st.network);
        Err(bad_code())
    }

    pub(super) async fn verify_email(&self, st: &ConnState, email: &str, code: Secret) -> Reply {
        let (_, user) = self
            .take_code(st, email, CodePurpose::VerifyEmail, &code)
            .await?;
        self.db.set_email_verified(user).await?;
        Ok(ServerMsg::EmailVerified)
    }

    pub(super) async fn reset_password(
        &self,
        st: &ConnState,
        email: &str,
        code: Secret,
        new_password: Secret,
    ) -> Reply {
        // Before spending the code: a refused password must not waste it.
        policy::validate_password(new_password.expose())?;
        let (email, user) = self
            .take_code(st, email, CodePurpose::ResetPassword, &code)
            .await?;
        let phc = self.hash(new_password).await?;
        // The code came through that address, which proves it too.
        self.db.set_email_verified(user).await?;
        let ended = self.db.set_password(user, phc, None).await?;
        self.end_sessions(&ended);
        self.limits.login.succeed(&(email.clone(), st.network));
        self.limits.known_networks.add((user, st.network));
        self.mailer.send(Mail {
            to: email,
            kind: MailKind::PasswordChanged,
        });
        Ok(ServerMsg::PasswordChanged)
    }

    // --- Login -----------------------------------------------------------

    pub(super) async fn login(
        &self,
        st: &mut ConnState,
        email: &str,
        plain: Secret,
        device: &str,
    ) -> Reply {
        if st.is_authenticated() {
            return Err(fail(ErrorCode::Invalid, "vous êtes déjà connecté"));
        }
        let email = normal_email(email);
        let here = (email.clone(), st.network);
        limited(self.limits.login_network.check(&st.network))?;
        limited(self.limits.login.check(&here))?;
        let row = self.db.auth_by_email(email.clone()).await?;
        let familiar = row.as_ref().is_some_and(|r| {
            self.limits
                .known_networks
                .contains(&(r.profile.id, st.network))
        });
        if !familiar {
            limited(self.limits.login_account.check(&email))?;
        }

        let phc = row.as_ref().map(|r| r.phc.clone());
        let good = self
            .hashing(move || match phc {
                Some(phc) => password::verify_password(plain.expose(), &phc),
                None => {
                    // Take as long as for a real account.
                    password::verify_nothing(plain.expose());
                    Ok(false)
                }
            })
            .await??;
        let Some(row) = row.filter(|_| good) else {
            self.limits.login.fail(&here);
            self.limits.login_account.fail(&email);
            self.limits.login_network.fail(&st.network);
            return Err(fail(
                ErrorCode::BadCredentials,
                "adresse ou mot de passe incorrect",
            ));
        };
        self.limits.login.succeed(&here);
        if self.settings.require_email && !row.email_verified {
            return Err(fail(
                ErrorCode::Unverified,
                "cette adresse n'a pas encore été vérifiée",
            ));
        }
        let device = clean_line(device, 60)
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "appareil inconnu".into());
        if row.totp {
            st.stage = Stage::AwaitingTotp {
                profile: row.profile,
                device,
            };
            return Ok(ServerMsg::TotpRequired);
        }
        self.start_session(st, row.profile, device).await
    }

    pub(super) async fn totp_verify(&self, st: &mut ConnState, code: Secret) -> Reply {
        let Stage::AwaitingTotp { profile, device } = &st.stage else {
            return Err(fail(ErrorCode::Protocol, "aucune connexion en cours"));
        };
        let (profile, device) = (profile.clone(), device.clone());
        self.second_factor(profile.id, &code).await?;
        self.start_session(st, profile, device).await
    }

    /// Accept a current authenticator code or an unused recovery code, once.
    async fn second_factor(&self, user: UserId, code: &Secret) -> Result<(), Fail> {
        limited(self.limits.confirm.check(&user))?;
        let typed: String = code
            .expose()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let good = if typed.len() == 6 && typed.bytes().all(|b| b.is_ascii_digit()) {
            let Some(row) = self.db.totp(user).await? else {
                return Err(fail(ErrorCode::Invalid, "second facteur inactif"));
            };
            let secret = self.unseal(&row.enc_secret)?;
            match totp::matching_step(&secret, &typed, unix_secs())? {
                // Each code works once, even within its 30 seconds.
                Some(step) => self.db.spend_totp_step(user, step).await?,
                None => false,
            }
        } else {
            let hash = recovery::hash_code(&typed);
            self.db.spend_recovery_code(user, hash).await?
        };
        if good {
            self.limits.confirm.succeed(&user);
            Ok(())
        } else {
            self.limits.confirm.fail(&user);
            Err(fail(ErrorCode::InvalidTotp, "code incorrect"))
        }
    }

    fn unseal(&self, sealed: &[u8]) -> Result<String, Fail> {
        let bytes = secretbox::open(&self.key, sealed)?;
        String::from_utf8(bytes).map_err(|_| Fail::from(AuthError::Crypto))
    }

    async fn start_session(&self, st: &mut ConnState, user: UserProfile, device: String) -> Reply {
        let token = token::generate_token();
        let session = self
            .db
            .create_session(user.id, token::hash_token(&token), device, now_ms())
            .await?;
        self.limits.known_networks.add((user.id, st.network));
        st.stage = Stage::Authenticated {
            user: user.id,
            session,
        };
        Ok(ServerMsg::LoginOk {
            session: SessionGrant { token, user },
        })
    }

    pub(super) async fn resume(&self, st: &mut ConnState, token: Secret) -> Reply {
        let hash = token::hash_token(token.expose());
        let Some((session, user)) = self.db.session_by_token(hash).await? else {
            return Err(fail(
                ErrorCode::BadCredentials,
                "session expirée : reconnectez-vous",
            ));
        };
        match st.stage {
            // Clients may send this again when unsure it was received.
            Stage::Authenticated { user: already, .. } if already == user.id => {}
            Stage::Authenticated { .. } => {
                return Err(fail(ErrorCode::Invalid, "vous êtes déjà connecté"));
            }
            _ => {
                self.db.touch_session(session, now_ms()).await?;
                self.limits.known_networks.add((user.id, st.network));
                st.stage = Stage::Authenticated {
                    user: user.id,
                    session,
                };
            }
        }
        Ok(ServerMsg::SessionResumed { user })
    }

    // --- Sessions --------------------------------------------------------

    pub(super) async fn logout(&self, st: &mut ConnState) -> Reply {
        let me = st.caller()?;
        self.db.delete_session(me.user, me.session).await?;
        if let Some(target) = self.calls.leave(me.conn) {
            self.announce_call(target).await;
        }
        self.go_offline(st).await;
        // Any other connection using the same session goes with it.
        self.end_sessions(&[me.session]);
        Ok(ServerMsg::Done)
    }

    pub(super) async fn list_sessions(&self, me: Caller) -> Reply {
        let sessions = self.db.list_sessions(me.user, me.session).await?;
        Ok(ServerMsg::SessionList { sessions })
    }

    pub(super) async fn revoke_session(&self, me: Caller, session: SessionId) -> Reply {
        if session == me.session {
            return Err(fail(
                ErrorCode::Invalid,
                "pour cet appareil, utilisez la déconnexion",
            ));
        }
        if !self.db.delete_session(me.user, session).await? {
            return Err(fail(ErrorCode::NotFound, "session inconnue"));
        }
        self.end_sessions(&[session]);
        Ok(ServerMsg::Done)
    }

    // --- Profile and password --------------------------------------------

    pub(super) async fn update_profile(&self, me: Caller, display_name: &str) -> Reply {
        let name = clean_line(display_name, MAX_NAME)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| {
                fail(
                    ErrorCode::Invalid,
                    format!("le nom affiché doit faire 1 à {MAX_NAME} caractères"),
                )
            })?;
        self.db.set_display_name(me.user, name).await?;
        let user = self.profile(me.user).await?;
        let mut people = self.acquaintances(me.user).await?;
        people.push(me.user);
        let msg = ServerMsg::UserUpdated { user };
        self.hub.push(people, Some(me.conn), msg.clone());
        Ok(msg)
    }

    pub(super) async fn profile(&self, user: UserId) -> Result<UserProfile, Fail> {
        self.db
            .profile_by_id(user)
            .await?
            .ok_or_else(|| fail(ErrorCode::NotFound, "personne inconnue"))
    }

    pub(super) async fn change_password(
        &self,
        me: Caller,
        current: Secret,
        new_password: Secret,
    ) -> Reply {
        policy::validate_password(new_password.expose())?;
        self.confirm_password(me.user, current).await?;
        let phc = self.hash(new_password).await?;
        let ended = self.db.set_password(me.user, phc, Some(me.session)).await?;
        self.end_sessions(&ended);
        if let Some(to) = self.db.email_of(me.user).await? {
            self.mailer.send(Mail {
                to,
                kind: MailKind::PasswordChanged,
            });
        }
        Ok(ServerMsg::PasswordChanged)
    }

    // --- Second factor ---------------------------------------------------

    pub(super) async fn enroll_begin(&self, me: Caller, plain: Secret) -> Reply {
        self.confirm_password(me.user, plain).await?;
        if self.db.totp(me.user).await?.is_some() {
            return Err(fail(
                ErrorCode::Invalid,
                "la double authentification est déjà active",
            ));
        }
        let user = self.profile(me.user).await?;
        let setup = totp::generate(&self.settings.name, &user.handle);
        let sealed = secretbox::seal(&self.key, setup.secret_b32.as_bytes())?;
        // Kept aside until confirmed: an abandoned enrolment changes nothing.
        self.db.put_pending_totp(me.user, sealed, now_ms()).await?;
        Ok(ServerMsg::TotpEnrollChallenge {
            secret_b32: setup.secret_b32.into(),
            uri: setup.uri.into(),
        })
    }

    pub(super) async fn enroll_confirm(&self, me: Caller, code: Secret) -> Reply {
        limited(self.limits.confirm.check(&me.user))?;
        let oldest = now_ms() - ENROLMENT_LIFETIME_MS;
        let Some(sealed) = self.db.pending_totp(me.user, oldest).await? else {
            return Err(fail(
                ErrorCode::Invalid,
                "aucune activation en cours : recommencez",
            ));
        };
        let secret = self.unseal(&sealed)?;
        let Some(step) = totp::matching_step(&secret, code.expose().trim(), unix_secs())? else {
            self.limits.confirm.fail(&me.user);
            return Err(fail(
                ErrorCode::InvalidTotp,
                "code incorrect : vérifiez l'heure de votre téléphone",
            ));
        };
        let codes = recovery::generate_codes(RECOVERY_CODES);
        let hashes = codes.iter().map(|c| recovery::hash_code(c)).collect();
        self.db.activate_totp(me.user, sealed, step, hashes).await?;
        Ok(ServerMsg::TotpEnrolled {
            recovery_codes: codes.into_iter().map(Secret::from).collect(),
        })
    }

    pub(super) async fn totp_disable(&self, me: Caller, plain: Secret, code: Secret) -> Reply {
        self.confirm_password(me.user, plain).await?;
        self.second_factor(me.user, &code).await?;
        self.db.disable_totp(me.user).await?;
        Ok(ServerMsg::Done)
    }

    // --- Everything at once ----------------------------------------------

    /// What a client needs to draw its first screen, in one message.
    pub(super) async fn sync(&self, me: Caller) -> Reply {
        let user = self.profile(me.user).await?;
        let totp_enabled = self.db.totp(me.user).await?.is_some();
        let servers = self.db.list_servers(me.user).await?;
        let dms = self.db.list_dms(me.user).await?;

        let mut readable: Vec<MessageTarget> =
            dms.iter().map(|d| MessageTarget::Dm(d.id)).collect();
        let mut callable: BTreeSet<MessageTarget> = readable.iter().copied().collect();
        let mut channel_servers = Vec::new();
        let mut people: HashSet<UserId> = dms
            .iter()
            .flat_map(|d| d.participants.iter().map(|p| p.id))
            .collect();
        for server in &servers {
            let Some(access) = self.access(server.id).await? else {
                continue;
            };
            people.extend(access.members.keys());
            for (channel, _) in access.visible_channels(me.user) {
                channel_servers.push((channel.id, server.id));
                let target = MessageTarget::Channel(channel.id);
                match channel.kind {
                    ChannelKind::Text => readable.push(target),
                    ChannelKind::Voice => {
                        callable.insert(target);
                    }
                }
            }
        }
        people.remove(&me.user);
        let calls = callable
            .into_iter()
            .map(|target| CallInfo {
                target,
                participants: self.calls.participants(target),
            })
            .filter(|c| !c.participants.is_empty())
            .collect();
        Ok(ServerMsg::Synced {
            user,
            totp_enabled,
            servers,
            dms,
            reads: self.db.read_states(me.user, readable).await?,
            online: self.hub.online_among(people),
            calls,
            channel_servers,
        })
    }
}
