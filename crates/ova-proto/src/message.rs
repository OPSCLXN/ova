//! The control-plane message catalogue (PLAN.md §7) and shared value types.
//!
//! [`ClientMsg`] travels client→server, [`ServerMsg`] server→client. Both are
//! `postcard`-encoded inside a [`crate::FrameKind::Control`] frame. The M2
//! subset covers accounts (register / login / TOTP / email verification /
//! session resume), user search, 1-1 DMs, message history and presence; later
//! milestones extend these enums (servers, roles, attachments, calls).

use std::fmt;

use serde::{Deserialize, Serialize};

/// Server-assigned user id.
pub type UserId = u64;
/// Server-assigned direct-message (conversation) id.
pub type DmId = u64;
/// Server-assigned message id (monotonic within a conversation).
pub type MessageId = u64;
/// Server-assigned server (guild) id.
pub type ServerId = u64;
/// Server-assigned channel id.
pub type ChannelId = u64;
/// Server-assigned role id.
pub type RoleId = u64;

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

/// A permission set, as a bitfield. Permissions are **authoritative on the
/// server** (PLAN.md §1.4): the server computes a member's effective set from
/// their roles and checks every action; the client never decides.
#[derive(Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Permissions(pub u64);

impl Permissions {
    /// See a channel and read its messages.
    pub const VIEW_CHANNEL: Self = Self(1 << 0);
    /// Post messages in a channel.
    pub const SEND_MESSAGES: Self = Self(1 << 1);
    /// Attach files/images to messages.
    pub const ATTACH_FILES: Self = Self(1 << 2);
    /// Delete/pin others' messages.
    pub const MANAGE_MESSAGES: Self = Self(1 << 3);
    /// Create/edit/delete channels.
    pub const MANAGE_CHANNELS: Self = Self(1 << 4);
    /// Create/edit/delete roles and assign them.
    pub const MANAGE_ROLES: Self = Self(1 << 5);
    /// Remove members.
    pub const KICK_MEMBERS: Self = Self(1 << 6);
    /// Ban members.
    pub const BAN_MEMBERS: Self = Self(1 << 7);
    /// Edit server settings.
    pub const MANAGE_SERVER: Self = Self(1 << 8);
    /// Join voice channels.
    pub const CONNECT: Self = Self(1 << 9);
    /// Speak in voice.
    pub const SPEAK: Self = Self(1 << 10);
    /// Share camera/screen.
    pub const VIDEO: Self = Self(1 << 11);
    /// Bypass every permission check.
    pub const ADMINISTRATOR: Self = Self(1 << 12);

    /// The named permissions, for [`Permissions::all`] and `Debug`.
    const NAMED: &'static [(Self, &'static str)] = &[
        (Self::VIEW_CHANNEL, "VIEW_CHANNEL"),
        (Self::SEND_MESSAGES, "SEND_MESSAGES"),
        (Self::ATTACH_FILES, "ATTACH_FILES"),
        (Self::MANAGE_MESSAGES, "MANAGE_MESSAGES"),
        (Self::MANAGE_CHANNELS, "MANAGE_CHANNELS"),
        (Self::MANAGE_ROLES, "MANAGE_ROLES"),
        (Self::KICK_MEMBERS, "KICK_MEMBERS"),
        (Self::BAN_MEMBERS, "BAN_MEMBERS"),
        (Self::MANAGE_SERVER, "MANAGE_SERVER"),
        (Self::CONNECT, "CONNECT"),
        (Self::SPEAK, "SPEAK"),
        (Self::VIDEO, "VIDEO"),
        (Self::ADMINISTRATOR, "ADMINISTRATOR"),
    ];

    /// The empty set.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// The raw bits.
    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Union of two sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether `self` contains every bit of `other`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Add `other`'s bits in place.
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Every named permission (a convenient "owner" default).
    #[must_use]
    pub fn all() -> Self {
        let mut acc = Self::empty();
        let mut i = 0;
        while i < Self::NAMED.len() {
            acc = acc.union(Self::NAMED[i].0);
            i += 1;
        }
        acc
    }

    /// The effective check: `ADMINISTRATOR` satisfies any requirement.
    #[must_use]
    pub fn allows(self, needed: Self) -> bool {
        self.contains(Self::ADMINISTRATOR) || self.contains(needed)
    }

    /// Construct from raw bits (unknown bits are kept, for forward-compat).
    #[must_use]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// Set-difference: `self` with every bit of `other` removed.
    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Apply a channel permission override: first clear the `deny` bits, then
    /// set the `allow` bits (allow wins ties). This is the per-channel layer on
    /// top of the role-union base (ADR-0031).
    #[must_use]
    pub const fn with_override(self, allow: Self, deny: Self) -> Self {
        Self((self.0 & !deny.0) | allow.0)
    }
}

impl fmt::Debug for Permissions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 0 {
            return f.write_str("Permissions(∅)");
        }
        let names: Vec<&str> = Self::NAMED
            .iter()
            .filter(|(p, _)| self.contains(*p))
            .map(|&(_, n)| n)
            .collect();
        write!(f, "Permissions({})", names.join(" | "))
    }
}

/// The kind of a server channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelKind {
    /// A text channel.
    Text,
    /// A voice channel (media plane arrives in M5).
    Voice,
}

/// A server (guild) summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuildSummary {
    /// Stable id.
    pub id: ServerId,
    /// Display name.
    pub name: String,
    /// Owner's user id.
    pub owner: UserId,
}

/// A channel within a server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    /// Stable id.
    pub id: ChannelId,
    /// Owning server.
    pub server: ServerId,
    /// Text or voice.
    pub kind: ChannelKind,
    /// Display name.
    pub name: String,
    /// Topic (may be empty).
    pub topic: String,
    /// Sort position.
    pub position: i32,
}

/// A role within a server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Role {
    /// Stable id.
    pub id: RoleId,
    /// Owning server.
    pub server: ServerId,
    /// Display name.
    pub name: String,
    /// Packed 0xRRGGBB colour.
    pub color: u32,
    /// Hierarchy position (higher = more senior).
    pub position: i32,
    /// This role's permission bits.
    pub permissions: Permissions,
}

/// A server member and their roles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// The member's public profile.
    pub user: UserProfile,
    /// Optional per-server nickname.
    pub nickname: Option<String>,
    /// Role ids held in this server.
    pub roles: Vec<RoleId>,
}

/// A participant in a voice channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceParticipant {
    /// The connected user.
    pub user: UserId,
    /// Whether their microphone is muted.
    pub muted: bool,
    /// Whether they are sharing their camera.
    pub camera: bool,
    /// Whether they are sharing their screen.
    pub screen: bool,
}

/// A video source a participant can publish into a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoSource {
    /// A camera feed.
    Camera,
    /// A screen / window share.
    Screen,
}

/// Who a per-channel permission override applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverrideTarget {
    /// Everyone with this role (use the `@everyone` role for a channel default).
    Role(RoleId),
    /// One specific member.
    Member(UserId),
}

/// A per-channel permission override: bits to force-allow and bits to
/// force-deny, layered on top of the server-wide role union (ADR-0031).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelOverride {
    /// Who it applies to.
    pub target: OverrideTarget,
    /// Permissions forced on.
    pub allow: Permissions,
    /// Permissions forced off (allow wins a tie).
    pub deny: Permissions,
}

/// Where a message lives: a direct conversation or a server channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageTarget {
    /// A 1-1 or group direct conversation.
    Dm(DmId),
    /// A server text channel.
    Channel(ChannelId),
}

/// A file attached to a message. The `hash` is a content address (BLAKE3-256
/// hex); the bytes live in the content-addressed store, shared across every
/// message that references the same content (§3 dedup).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Content address: BLAKE3-256 hex of the bytes (64 chars).
    pub hash: String,
    /// Original file name (advisory, client-declared).
    pub name: String,
    /// MIME type (advisory, client-declared).
    pub mime: String,
    /// Size in bytes (server-verified against the stored blob).
    pub size: u64,
}

/// A chat message as persisted and broadcast.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Id, monotonic within its conversation.
    pub id: MessageId,
    /// The conversation (DM or channel) this message belongs to.
    pub target: MessageTarget,
    /// Author's user id.
    pub author: UserId,
    /// Message text.
    pub body: String,
    /// Attachments referenced by content hash (may be empty).
    pub attachments: Vec<Attachment>,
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
    /// The caller lacks permission for this action.
    Forbidden,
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
    /// Create a group DM with several other users (and an optional name).
    CreateGroup {
        /// Optional group name.
        name: Option<String>,
        /// The other members (the caller is added automatically).
        members: Vec<UserId>,
    },
    /// Send a message to a DM or channel. `nonce` lets the client correlate.
    SendMessage {
        /// Target conversation.
        target: MessageTarget,
        /// Message text.
        body: String,
        /// Attachments (each hash must have been offered+unlocked first).
        attachments: Vec<Attachment>,
        /// Client-chosen correlation nonce.
        nonce: u64,
    },
    /// Begin attaching a file identified by its content hash. The server
    /// answers with [`ServerMsg::AttachNeedUpload`] (new content) or
    /// [`ServerMsg::AttachChallenge`] (already stored — prove you hold it, so
    /// the dedup "skip" is not an existence oracle, §3).
    AttachOffer {
        /// Content address (BLAKE3-256 hex).
        hash: String,
        /// Declared size in bytes.
        size: u64,
        /// Declared MIME type.
        mime: String,
        /// Declared file name.
        name: String,
    },
    /// Answer a possession challenge with the raw content bytes of the
    /// requested window.
    AttachProof {
        /// The blob being proven.
        hash: String,
        /// The content bytes at the challenged `[offset, offset+len)`.
        window: Vec<u8>,
    },
    /// Upload a blob's full content (used when the server asked for it).
    AttachUpload {
        /// Content address the bytes must hash to.
        hash: String,
        /// The whole content.
        bytes: Vec<u8>,
    },
    /// Request a page of history, older than `before` (or the latest).
    History {
        /// Target conversation.
        target: MessageTarget,
        /// Return messages with id strictly below this, or latest if `None`.
        before: Option<MessageId>,
        /// Maximum messages to return (server clamps).
        limit: u16,
    },
    /// List the servers (guilds) the user belongs to.
    ListServers,
    /// Create a server; the caller becomes owner.
    CreateServer {
        /// Server name.
        name: String,
    },
    /// Create a channel in a server (needs `MANAGE_CHANNELS`).
    CreateChannel {
        /// Owning server.
        server: ServerId,
        /// Text or voice.
        kind: ChannelKind,
        /// Channel name.
        name: String,
        /// Topic (may be empty).
        topic: String,
    },
    /// List a server's channels (needs membership).
    ListChannels {
        /// The server.
        server: ServerId,
    },
    /// Create a role in a server (needs `MANAGE_ROLES`).
    CreateRole {
        /// Owning server.
        server: ServerId,
        /// Role name.
        name: String,
        /// Packed 0xRRGGBB colour.
        color: u32,
        /// Permission bits.
        permissions: Permissions,
    },
    /// List a server's roles (needs membership).
    ListRoles {
        /// The server.
        server: ServerId,
    },
    /// Assign a role to a member (needs `MANAGE_ROLES`).
    AssignRole {
        /// Owning server.
        server: ServerId,
        /// Target member.
        member: UserId,
        /// Role to add.
        role: RoleId,
    },
    /// List a server's members (needs membership).
    ListMembers {
        /// The server.
        server: ServerId,
    },
    /// Create an invite code for a server (needs `MANAGE_SERVER`).
    CreateInvite {
        /// The server.
        server: ServerId,
    },
    /// Join a server via an invite code.
    JoinInvite {
        /// The invite code.
        code: String,
    },
    /// Join a voice channel (the media plane then carries audio datagrams).
    JoinVoice {
        /// The voice channel to join.
        channel: ChannelId,
    },
    /// Leave the current voice channel.
    LeaveVoice,
    /// Mute or unmute self in the current voice channel.
    SetMute {
        /// Whether the microphone is muted.
        muted: bool,
    },
    /// Start or stop publishing a video source (camera or screen) in the current
    /// voice channel. The media plane then carries the video datagrams.
    SetVideo {
        /// Which source to toggle.
        source: VideoSource,
        /// Whether it is now being shared.
        on: bool,
    },
    /// Create or replace a per-channel permission override (requires
    /// `MANAGE_ROLES` in that channel; cannot touch bits the caller lacks).
    SetChannelPermissions {
        /// The channel.
        channel: ChannelId,
        /// Who the override is for.
        target: OverrideTarget,
        /// Bits to force-allow.
        allow: Permissions,
        /// Bits to force-deny.
        deny: Permissions,
    },
    /// Remove a per-channel permission override.
    ClearChannelPermissions {
        /// The channel.
        channel: ChannelId,
        /// Whose override to remove.
        target: OverrideTarget,
    },
    /// List a channel's permission overrides.
    ListChannelPermissions {
        /// The channel.
        channel: ChannelId,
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
    /// A group DM was created (pushed to every participant, including the
    /// creator).
    GroupCreated {
        /// The group DM id.
        dm: DmId,
        /// Optional group name.
        name: Option<String>,
        /// Everyone in the group (creator included).
        participants: Vec<UserProfile>,
    },
    /// The offered blob is not stored: upload its bytes with
    /// [`ClientMsg::AttachUpload`].
    AttachNeedUpload {
        /// The blob awaited.
        hash: String,
    },
    /// The offered blob is already stored: prove possession by returning the
    /// content bytes in `[offset, offset+len)` via [`ClientMsg::AttachProof`].
    AttachChallenge {
        /// The blob being challenged.
        hash: String,
        /// Window start offset.
        offset: u64,
        /// Window length in bytes.
        len: u64,
    },
    /// The blob is stored and unlocked for this connection: it may now be
    /// referenced as an attachment in a message.
    AttachReady {
        /// The blob now available.
        hash: String,
    },
    /// A new message (echo to the sender, or delivery to a recipient). The
    /// conversation is `msg.target`.
    Message {
        /// The message.
        msg: ChatMessage,
    },
    /// A page of history, newest-first within the page.
    HistoryPage {
        /// The conversation it belongs to.
        target: MessageTarget,
        /// The messages (at most the requested limit).
        messages: Vec<ChatMessage>,
        /// Whether older messages remain.
        more: bool,
    },
    /// The servers the user belongs to.
    ServerList {
        /// The user's servers.
        servers: Vec<GuildSummary>,
    },
    /// A server was created (caller is owner).
    ServerCreated {
        /// The new server.
        server: GuildSummary,
    },
    /// A channel was created.
    ChannelCreated {
        /// The new channel.
        channel: Channel,
    },
    /// A server's channels.
    ChannelList {
        /// The server.
        server: ServerId,
        /// Its channels, by position.
        channels: Vec<Channel>,
    },
    /// A role was created.
    RoleCreated {
        /// The new role.
        role: Role,
    },
    /// A server's roles.
    RoleList {
        /// The server.
        server: ServerId,
        /// Its roles, by position.
        roles: Vec<Role>,
    },
    /// A role was assigned to a member.
    RoleAssigned {
        /// The server.
        server: ServerId,
        /// The member.
        member: UserId,
        /// The role added.
        role: RoleId,
    },
    /// A server's members.
    MemberList {
        /// The server.
        server: ServerId,
        /// Its members and their roles.
        members: Vec<Member>,
    },
    /// An invite code was created.
    InviteCreated {
        /// The server.
        server: ServerId,
        /// The opaque invite code.
        code: String,
    },
    /// The user joined a server.
    JoinedServer {
        /// The joined server.
        server: GuildSummary,
    },
    /// The current roster of a voice channel (pushed to its members on every
    /// change, and sent to a member when they join).
    VoiceState {
        /// The voice channel.
        channel: ChannelId,
        /// Everyone currently connected to it.
        participants: Vec<VoiceParticipant>,
    },
    /// Confirmation that the caller left a voice channel.
    VoiceLeft {
        /// The channel left.
        channel: ChannelId,
    },
    /// A channel's permission overrides changed or were requested.
    ChannelPermissions {
        /// The channel.
        channel: ChannelId,
        /// Its current overrides.
        overrides: Vec<ChannelOverride>,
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
            target: MessageTarget::Dm(42),
            body: "bonjour".into(),
            attachments: vec![Attachment {
                hash: "a".repeat(64),
                name: "chat.png".into(),
                mime: "image/png".into(),
                size: 1234,
            }],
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
            target: MessageTarget::Dm(1),
            messages: vec![ChatMessage {
                id: 5,
                target: MessageTarget::Dm(1),
                author: 7,
                body: "hi".into(),
                attachments: Vec::new(),
                created_unix_ms: 1_700_000_000_000,
            }],
            more: true,
        };
        let payload = postcard::to_stdvec(&msg).unwrap();
        assert_eq!(decode_control::<ServerMsg>(&payload).unwrap(), msg);

        let none = ClientMsg::History {
            target: MessageTarget::Dm(1),
            before: None,
            limit: 50,
        };
        let some = ClientMsg::History {
            target: MessageTarget::Dm(1),
            before: Some(10),
            limit: 50,
        };
        assert_ne!(
            postcard::to_stdvec(&none).unwrap(),
            postcard::to_stdvec(&some).unwrap()
        );
    }

    #[test]
    fn permissions_semantics() {
        let p = Permissions::VIEW_CHANNEL.union(Permissions::SEND_MESSAGES);
        assert!(p.contains(Permissions::VIEW_CHANNEL));
        assert!(!p.contains(Permissions::MANAGE_ROLES));
        // ADMINISTRATOR satisfies any requirement via `allows`, not `contains`.
        let admin = Permissions::ADMINISTRATOR;
        assert!(admin.allows(Permissions::BAN_MEMBERS));
        assert!(!admin.contains(Permissions::BAN_MEMBERS));
        assert!(Permissions::all().contains(Permissions::ADMINISTRATOR));
        // Round-trips as its bitfield.
        let back: Permissions = postcard::from_bytes(&postcard::to_stdvec(&p).unwrap()).unwrap();
        assert_eq!(back, p);
        assert_eq!(format!("{:?}", Permissions::empty()), "Permissions(∅)");
    }

    #[test]
    fn channel_override_layers_deny_then_allow() {
        let base = Permissions::VIEW_CHANNEL
            .union(Permissions::SEND_MESSAGES)
            .union(Permissions::SPEAK);
        // Deny SEND_MESSAGES, allow MANAGE_MESSAGES; VIEW_CHANNEL and SPEAK stay.
        let got = base.with_override(Permissions::MANAGE_MESSAGES, Permissions::SEND_MESSAGES);
        assert!(got.contains(Permissions::VIEW_CHANNEL));
        assert!(got.contains(Permissions::SPEAK));
        assert!(got.contains(Permissions::MANAGE_MESSAGES));
        assert!(!got.contains(Permissions::SEND_MESSAGES));
        // Allow beats deny on the same bit.
        let tie = base.with_override(Permissions::SEND_MESSAGES, Permissions::SEND_MESSAGES);
        assert!(tie.contains(Permissions::SEND_MESSAGES));
        // difference / from_bits round-trip.
        assert_eq!(
            base.difference(Permissions::SPEAK),
            Permissions::from_bits(base.bits() & !Permissions::SPEAK.bits())
        );
    }

    #[test]
    fn channel_override_message_round_trips() {
        let msg = ClientMsg::SetChannelPermissions {
            channel: 9,
            target: OverrideTarget::Member(42),
            allow: Permissions::CONNECT,
            deny: Permissions::SPEAK,
        };
        let framed = encode_control(&msg).unwrap();
        let mut d = FrameDecoder::new();
        d.push(&framed);
        let payload = d.next_frame().unwrap().unwrap().1;
        assert_eq!(decode_control::<ClientMsg>(&payload).unwrap(), msg);
    }

    #[test]
    fn channel_message_round_trips() {
        let msg = ClientMsg::SendMessage {
            target: MessageTarget::Channel(7),
            body: "in a channel".into(),
            attachments: Vec::new(),
            nonce: 3,
        };
        let framed = encode_control(&msg).unwrap();
        let mut d = FrameDecoder::new();
        d.push(&framed);
        let payload = d.next_frame().unwrap().unwrap().1;
        assert_eq!(decode_control::<ClientMsg>(&payload).unwrap(), msg);
    }
}
