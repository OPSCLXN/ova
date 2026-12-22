//! The control-plane message catalogue (PLAN.md §7) and shared value types.
//!
//! [`ClientMsg`] travels client→server, [`ServerMsg`] server→client. Both are
//! `postcard`-encoded inside a [`crate::FrameKind::Control`] frame. The M2
//! subset covers accounts (register / login / TOTP / email verification /
//! session resume), user search, 1-1 DMs, message history and presence; later
//! milestones extend these enums (servers, roles, attachments, calls).

use serde::{Deserialize, Serialize};

/// Server-assigned user id.
pub type UserId = u64;
/// Server-assigned direct-message (conversation) id.
pub type DmId = u64;
/// Server-assigned message id (monotonic within a DM).
pub type MessageId = u64;

/// A user's public profile, as shown to others.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserProfile {
    /// Stable id.
    pub id: UserId,
    /// Globally unique handle (e.g. `sano`).
    pub handle: String,
    /// Free-form display name (not unique).
    pub display_name: String,
}

/// Coarse online state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Presence {
    /// The user has at least one live connection.
    Online,
    /// The user has no live connection.
    Offline,
}

/// A chat message as persisted and broadcast.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Id, monotonic within its DM.
    pub id: MessageId,
    /// The DM this message belongs to.
    pub dm: DmId,
    /// Author's user id.
    pub author: UserId,
    /// Message text.
    pub body: String,
    /// Creation time, Unix milliseconds.
    pub created_unix_ms: u64,
}

/// A granted session: the opaque token plus who it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGrant {
    /// Opaque, server-revocable session token (bearer secret).
    pub token: String,
    /// The authenticated user's profile.
    pub user: UserProfile,
}

/// Stable error classes the server can return.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    /// Wrong email/password.
    BadCredentials,
    /// Requested handle is already taken.
    HandleTaken,
    /// Email is already registered.
    EmailTaken,
    /// The action needs authentication the connection does not have.
    NotAuthenticated,
    /// Too many attempts; back off.
    RateLimited,
    /// TOTP code missing or wrong.
    InvalidTotp,
    /// Target (user/DM/message) not found.
    NotFound,
    /// Account exists but email is not yet verified.
    Unverified,
    /// The message was malformed or out of sequence.
    Protocol,
    /// Unexpected server-side failure.
    Internal,
}

/// Messages sent by the client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMsg {
    /// Create an account. The server emails a verification token.
    Register {
        /// Login email.
        email: String,
        /// Desired unique handle.
        handle: String,
        /// Display name.
        display_name: String,
        /// Plaintext password (hashed server-side with Argon2id; never stored).
        password: String,
    },
    /// Verify an email address with the token from the verification mail.
    VerifyEmail {
        /// Opaque verification token.
        token: String,
    },
    /// Begin a login. The server replies `LoginOk` or `TotpRequired`.
    Login {
        /// Login email.
        email: String,
        /// Plaintext password.
        password: String,
    },
    /// Provide the TOTP code (or a recovery code) after `TotpRequired`.
    TotpVerify {
        /// 6-digit TOTP code or a one-time recovery code.
        code: String,
    },
    /// Resume a session on a fresh connection using a stored token.
    ResumeSession {
        /// Previously granted session token.
        token: String,
    },
    /// Revoke the current session.
    Logout,
    /// Begin TOTP enrollment; server returns a secret + provisioning URI.
    TotpEnrollBegin,
    /// Confirm TOTP enrollment with a freshly generated code.
    TotpEnrollConfirm {
        /// Current 6-digit code from the authenticator app.
        code: String,
    },
    /// Look up a user by exact handle.
    SearchUser {
        /// Handle to resolve.
        handle: String,
    },
    /// Open (or fetch) a 1-1 DM with another user.
    OpenDm {
        /// The other participant.
        user: UserId,
    },
    /// Send a message to a DM. `nonce` lets the client correlate the echo.
    SendMessage {
        /// Target DM.
        dm: DmId,
        /// Message text.
        body: String,
        /// Client-chosen correlation nonce.
        nonce: u64,
    },
    /// Request a page of history, older than `before` (or the latest).
    History {
        /// Target DM.
        dm: DmId,
        /// Return messages with id strictly below this, or latest if `None`.
        before: Option<MessageId>,
        /// Maximum messages to return (server clamps).
        limit: u16,
    },
    /// Liveness/keepalive.
    Ping,
}

/// Messages sent by the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMsg {
    /// Registration accepted.
    Registered {
        /// Whether the client must verify email before logging in.
        needs_email_verification: bool,
    },
    /// Email verification succeeded.
    EmailVerified,
    /// Login (and any required 2FA) succeeded.
    LoginOk {
        /// The granted session.
        session: SessionGrant,
    },
    /// Password accepted but TOTP is required; client must send `TotpVerify`.
    TotpRequired,
    /// Enrollment challenge: show the URI as a QR/secret in an authenticator.
    TotpEnrollChallenge {
        /// Base32 TOTP secret.
        secret_b32: String,
        /// `otpauth://` provisioning URI.
        uri: String,
    },
    /// Enrollment confirmed; these one-time recovery codes are shown once.
    TotpEnrolled {
        /// One-time recovery codes (plaintext, shown once).
        recovery_codes: Vec<String>,
    },
    /// A resumed session's owner.
    SessionResumed {
        /// The authenticated user's profile.
        user: UserProfile,
    },
    /// A user search hit.
    UserFound {
        /// The matched profile.
        user: UserProfile,
    },
    /// A user search miss.
    UserNotFound {
        /// The handle that was searched.
        handle: String,
    },
    /// A DM was opened/fetched.
    DmOpened {
        /// The DM id.
        dm: DmId,
        /// The other participant.
        participant: UserProfile,
    },
    /// A new message (echo to the sender, or delivery to a recipient).
    Message {
        /// The DM it belongs to.
        dm: DmId,
        /// The message.
        msg: ChatMessage,
    },
    /// A page of history, newest-first within the page.
    HistoryPage {
        /// The DM it belongs to.
        dm: DmId,
        /// The messages (at most the requested limit).
        messages: Vec<ChatMessage>,
        /// Whether older messages remain.
        more: bool,
    },
    /// A presence change for a user the client shares a DM with.
    Presence {
        /// The user whose presence changed.
        user: UserId,
        /// New presence.
        presence: Presence,
    },
    /// Keepalive reply.
    Pong,
    /// An error in response to the client's last action.
    Error {
        /// Stable error class.
        code: ErrorCode,
        /// Human-readable detail (not for machine logic).
        detail: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{decode_control, encode_control, FrameDecoder, FrameKind};

    fn profile() -> UserProfile {
        UserProfile {
            id: 7,
            handle: "sano".into(),
            display_name: "Sano".into(),
        }
    }

    #[test]
    fn client_msg_round_trips_through_a_frame() {
        let msg = ClientMsg::SendMessage {
            dm: 42,
            body: "bonjour".into(),
            nonce: 99,
        };
        let framed = encode_control(&msg).unwrap();

        let mut d = FrameDecoder::new();
        d.push(&framed);
        let (kind, payload) = d.next_frame().unwrap().unwrap();
        assert_eq!(kind, FrameKind::Control);
        let back: ClientMsg = decode_control(&payload).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn server_msg_round_trips() {
        let msg = ServerMsg::LoginOk {
            session: SessionGrant {
                token: "tok".into(),
                user: profile(),
            },
        };
        let framed = encode_control(&msg).unwrap();
        let mut d = FrameDecoder::new();
        d.push(&framed);
        let payload = d.next_frame().unwrap().unwrap().1;
        assert_eq!(decode_control::<ServerMsg>(&payload).unwrap(), msg);
    }

    #[test]
    fn enum_variants_are_distinct_on_the_wire() {
        // Two different messages must not decode to the same bytes.
        let a = encode_control(&ClientMsg::Ping).unwrap();
        let b = encode_control(&ClientMsg::Logout).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn optional_and_vec_fields_survive() {
        let msg = ServerMsg::HistoryPage {
            dm: 1,
            messages: vec![ChatMessage {
                id: 5,
                dm: 1,
                author: 7,
                body: "hi".into(),
                created_unix_ms: 1_700_000_000_000,
            }],
            more: true,
        };
        let payload = postcard::to_stdvec(&msg).unwrap();
        assert_eq!(decode_control::<ServerMsg>(&payload).unwrap(), msg);

        let none = ClientMsg::History {
            dm: 1,
            before: None,
            limit: 50,
        };
        let some = ClientMsg::History {
            dm: 1,
            before: Some(10),
            limit: 50,
        };
        assert_ne!(
            postcard::to_stdvec(&none).unwrap(),
            postcard::to_stdvec(&some).unwrap()
        );
    }
}
