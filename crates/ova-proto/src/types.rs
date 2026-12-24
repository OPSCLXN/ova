//! Shared value types carried by the message catalogue.
//!
//! These are plain data: ids, profiles, permission sets, server and channel
//! descriptions, chat messages. The requests and events that move them around
//! live in [`crate::message`].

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
/// Server-assigned id of one login session (one device).
pub type SessionId = u64;
/// A one-shot number authorising one blob transfer stream. It is issued on the
/// authenticated control stream and echoed in the header of the data stream, so
/// the data stream itself carries no credentials.
pub type Ticket = u64;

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
    /// Delete others' messages.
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

    /// The named permissions, for [`Permissions::named`] and `Debug`.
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

    /// Every permission with its stable name, in bit order (used by settings
    /// screens and by [`fmt::Debug`]).
    #[must_use]
    pub const fn named() -> &'static [(Self, &'static str)] {
        Self::NAMED
    }

    /// What `@everyone` may do in a new server.
    #[must_use]
    pub const fn default_everyone() -> Self {
        Self(
            Self::VIEW_CHANNEL.0
                | Self::SEND_MESSAGES.0
                | Self::ATTACH_FILES.0
                | Self::CONNECT.0
                | Self::SPEAK.0
                | Self::VIDEO.0,
        )
    }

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
    /// A voice channel.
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

/// A participant in a call.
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum VideoSource {
    /// A camera feed.
    Camera,
    /// A screen / window share.
    Screen,
}

/// Who a per-channel permission override applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

/// A conversation: where a message lives, and where a call takes place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MessageTarget {
    /// A 1-1 or group direct conversation.
    Dm(DmId),
    /// A server channel.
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
    /// When the author last edited it, if ever.
    pub edited_unix_ms: Option<u64>,
    /// The message this one answers, in the same conversation. The target may
    /// since have been deleted.
    pub reply_to: Option<MessageId>,
}

/// A 1-1 or group conversation as listed for one of its participants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DmSummary {
    /// Stable id.
    pub id: DmId,
    /// Whether this is a group (several people, may be renamed or left).
    pub is_group: bool,
    /// Group name, if one was given.
    pub name: Option<String>,
    /// Everyone in the conversation, the reader included.
    pub participants: Vec<UserProfile>,
    /// Time of the last message, Unix milliseconds (0 if empty).
    pub last_activity_ms: u64,
}

/// How far a user has read a conversation, and what is new in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadState {
    /// The conversation.
    pub target: MessageTarget,
    /// Everything up to and including this message has been read.
    pub last_read: MessageId,
    /// Messages from others since then (the server stops counting at
    /// [`ReadState::UNREAD_CAP`]).
    pub unread: u32,
    /// How many of those mention the reader.
    pub mentions: u32,
    /// The last message sent on the server, anywhere, when they were counted. Later
    /// ones may be heard of first: they are to be added.
    pub counted_to: MessageId,
}

impl ReadState {
    /// Counting stops here; clients show it as "99+".
    pub const UNREAD_CAP: u32 = 100;

    /// Everything read up to this message, and nothing known of what follows.
    #[must_use]
    pub fn read_to(target: MessageTarget, message: MessageId) -> Self {
        Self {
            target,
            last_read: message,
            unread: 0,
            mentions: 0,
            counted_to: message,
        }
    }
}

/// An ongoing call and who is in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallInfo {
    /// The voice channel or direct conversation hosting the call.
    pub target: MessageTarget,
    /// Everyone connected.
    pub participants: Vec<VoiceParticipant>,
}

/// Everything a member needs to display one server, already filtered down to
/// what that member may see.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSnapshot {
    /// The server.
    pub server: GuildSummary,
    /// The channels the member may view, by position.
    pub channels: Vec<Channel>,
    /// The member's effective permissions in each of `channels`, same order.
    pub channel_permissions: Vec<Permissions>,
    /// What the member has left to read in each of `channels`.
    pub reads: Vec<ReadState>,
    /// The member's server-wide permissions.
    pub permissions: Permissions,
    /// Roles, by ascending position (`@everyone` first).
    pub roles: Vec<Role>,
    /// Members.
    pub members: Vec<Member>,
    /// Which members are online.
    pub online: Vec<UserId>,
    /// Calls in progress in the voice channels the member may view.
    pub calls: Vec<CallInfo>,
}

/// One of a user's login sessions, for the "my devices" screen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// Session id, for revocation.
    pub id: SessionId,
    /// Client-declared device label.
    pub device: String,
    /// Creation time, Unix milliseconds.
    pub created_unix_ms: u64,
    /// Last use, Unix milliseconds.
    pub last_seen_unix_ms: u64,
    /// Whether this is the session asking.
    pub current: bool,
}

/// A banned user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BanInfo {
    /// Who.
    pub user: UserProfile,
    /// Reason given (may be empty).
    pub reason: String,
    /// When, Unix milliseconds.
    pub banned_unix_ms: u64,
}

/// An invite to a server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteInfo {
    /// The code to type.
    pub code: String,
    /// Creation time, Unix milliseconds.
    pub created_unix_ms: u64,
    /// Expiry time, Unix milliseconds (`None` = never).
    pub expires_unix_ms: Option<u64>,
    /// How many joins it allows (`None` = unlimited).
    pub max_uses: Option<u32>,
    /// How many joins it has served.
    pub uses: u32,
}

/// What a server says about itself before login.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// Operator-chosen name.
    pub name: String,
    /// Server software version.
    pub version: String,
    /// Whether new accounts may be created.
    pub open_registration: bool,
    /// Whether an account must confirm its e-mail before logging in.
    pub email_verification: bool,
    /// Whether the server can send e-mail at all (password reset needs it).
    pub email_available: bool,
    /// Largest accepted attachment, in bytes.
    pub max_attachment_bytes: u64,
    /// Kilobits per second accepted from each participant in a call.
    pub max_stream_kbps: u32,
}

/// A granted session: the opaque token plus who it belongs to.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGrant {
    /// Opaque, server-revocable session token (bearer secret).
    pub token: String,
    /// The authenticated user's profile.
    pub user: UserProfile,
}

impl fmt::Debug for SessionGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token is a bearer secret: never let it reach a log.
        f.debug_struct("SessionGrant")
            .field("token", &"**redacted**")
            .field("user", &self.user)
            .finish()
    }
}
