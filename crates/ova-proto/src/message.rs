//! The control-plane message catalogue (PLAN.md §7).
//!
//! [`ClientMsg`] travels client→server inside a [`ClientFrame`], [`ServerMsg`]
//! server→client inside a [`ServerFrame`]. Both are `postcard`-encoded inside a
//! [`crate::FrameKind::Control`] frame.
//!
//! # Contract
//!
//! - Every request gets **exactly one** reply, whose [`ServerFrame::re`] is the
//!   request's id: a specific result, [`ServerMsg::Done`], or
//!   [`ServerMsg::Error`].
//! - Everything else is an unsolicited event (`re == None`): new messages,
//!   presence, call rosters, changes made by others.
//! - Structural changes to a server (channels, roles, permissions) are announced
//!   with [`ServerMsg::ServerChanged`]; the client answers by asking for a fresh
//!   [`ServerSnapshot`]. The server filters each snapshot for its reader, so no
//!   client ever has to compute visibility — or could get it wrong.
//! - Bulk bytes never travel here. Files use dedicated streams authorised by a
//!   one-shot [`Ticket`]; audio and video use datagrams.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::types::{
    Attachment, BanInfo, CallInfo, Channel, ChannelId, ChannelKind, ChannelOverride, ChatMessage,
    DmId, DmSummary, GuildSummary, InviteInfo, Member, MessageId, MessageTarget, OverrideTarget,
    Permissions, Presence, ReadState, Role, RoleId, ServerId, ServerInfo, ServerSnapshot,
    SessionGrant, SessionId, SessionInfo, Ticket, UserId, UserProfile, VideoSource,
    VoiceParticipant,
};

/// Attachments up to this size may travel inline in [`ClientMsg::AttachUpload`]
/// instead of opening a data stream.
pub const MAX_INLINE_ATTACHMENT: usize = 128 * 1024;

/// Most packets one [`ClientMsg::ResendVideo`] may ask for.
pub const MAX_RESEND: usize = 64;

/// A password or one-time code in transit. Behaves like a string but never
/// prints itself, so a stray `{:?}` in a log line cannot leak it.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Secret(String);

impl Secret {
    /// The secret itself.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Take the secret out.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl From<String> for Secret {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for Secret {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(**redacted**)")
    }
}

/// A request with the id its reply will carry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientFrame {
    /// Client-chosen request id, unique among the client's pending requests.
    pub id: u32,
    /// The request.
    pub msg: ClientMsg,
}

/// A reply or an event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerFrame {
    /// The request this answers, or `None` for an event.
    pub re: Option<u32>,
    /// The reply or event.
    pub msg: ServerMsg,
}

/// [`ServerFrame`] by reference, encoding to the same bytes: an event shared by
/// many connections need not be copied for each.
#[derive(Debug, Serialize)]
pub struct ServerFrameRef<'a> {
    /// See [`ServerFrame::re`].
    pub re: Option<u32>,
    /// See [`ServerFrame::msg`].
    pub msg: &'a ServerMsg,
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
    /// An e-mailed code is wrong or has expired.
    InvalidCode,
    /// Target (user/DM/message) not found, or not visible to the caller.
    NotFound,
    /// Account exists but email is not yet verified.
    Unverified,
    /// The message was malformed or out of sequence.
    Protocol,
    /// A field breaks a rule the user can fix (length, format…).
    Invalid,
    /// The caller lacks permission for this action.
    Forbidden,
    /// The caller is banned from this server.
    Banned,
    /// The file exceeds the server's limits.
    TooLarge,
    /// The operator has disabled this feature.
    Disabled,
    /// Unexpected server-side failure.
    Internal,
}

/// Why a user is no longer in a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemovalReason {
    /// They left.
    Left,
    /// They were kicked.
    Kicked,
    /// They were banned.
    Banned,
    /// The server was deleted.
    Deleted,
}

/// Why a call ended for this connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallEnd {
    /// The caller asked to leave.
    Left,
    /// The same user joined a call from another device.
    MovedElsewhere,
    /// Access was withdrawn (kick, ban, permission change, channel deleted).
    Removed,
}

/// Messages sent by the client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMsg {
    // --- Before login ----------------------------------------------------
    /// Ask what this server is. → [`ServerMsg::Welcome`]
    Hello,
    /// Create an account. The server emails a verification code if it requires
    /// one. → [`ServerMsg::Registered`]
    Register {
        /// Login email.
        email: String,
        /// Desired unique handle.
        handle: String,
        /// Display name.
        display_name: String,
        /// Password (hashed server-side with Argon2id; never stored).
        password: Secret,
    },
    /// Verify an email address with the code from the verification mail.
    /// → [`ServerMsg::EmailVerified`]
    VerifyEmail {
        /// The address being verified.
        email: String,
        /// The code from the mail.
        code: Secret,
    },
    /// Send a new verification code. → [`ServerMsg::Done`], whether or not the
    /// address is known.
    ResendVerification {
        /// The address awaiting verification.
        email: String,
    },
    /// Email a password-reset code. → [`ServerMsg::Done`], whether or not the
    /// address is known (no account oracle).
    RequestPasswordReset {
        /// The account's address.
        email: String,
    },
    /// Set a new password with the code from the reset mail. Ends every session
    /// of the account. → [`ServerMsg::PasswordChanged`]
    ResetPassword {
        /// The account's address.
        email: String,
        /// The code from the mail.
        code: Secret,
        /// The new password.
        new_password: Secret,
    },
    /// Begin a login. → [`ServerMsg::LoginOk`] or [`ServerMsg::TotpRequired`]
    Login {
        /// Login email.
        email: String,
        /// Password.
        password: Secret,
        /// Label shown in the user's device list.
        device: String,
    },
    /// Provide the TOTP code (or a recovery code) after `TotpRequired`.
    /// → [`ServerMsg::LoginOk`]
    TotpVerify {
        /// 6-digit TOTP code or a one-time recovery code.
        code: Secret,
    },
    /// Resume a session on a fresh connection using a stored token.
    /// → [`ServerMsg::SessionResumed`]
    ResumeSession {
        /// Previously granted session token.
        token: Secret,
    },

    // --- Account ---------------------------------------------------------
    /// Revoke the current session. → [`ServerMsg::Done`]
    Logout,
    /// Everything needed to draw the home screen. → [`ServerMsg::Synced`]
    Sync,
    /// Change the display name. → [`ServerMsg::Done`]
    UpdateProfile {
        /// The new display name.
        display_name: String,
    },
    /// Change the password; ends every *other* session.
    /// → [`ServerMsg::PasswordChanged`]
    ChangePassword {
        /// The current password.
        current: Secret,
        /// The new one.
        new_password: Secret,
    },
    /// Begin TOTP enrollment. Any factor already active stays active until the
    /// new one is confirmed. → [`ServerMsg::TotpEnrollChallenge`]
    TotpEnrollBegin {
        /// The account password: a stolen session must not be enough to replace
        /// the second factor.
        password: Secret,
    },
    /// Confirm TOTP enrollment with a freshly generated code.
    /// → [`ServerMsg::TotpEnrolled`]
    TotpEnrollConfirm {
        /// Current 6-digit code from the authenticator app.
        code: Secret,
    },
    /// Turn TOTP off. → [`ServerMsg::Done`]
    TotpDisable {
        /// The account password.
        password: Secret,
        /// A current TOTP code or a recovery code.
        code: Secret,
    },
    /// List the account's sessions. → [`ServerMsg::SessionList`]
    ListSessions,
    /// Sign a device out. → [`ServerMsg::Done`]
    RevokeSession {
        /// The session to end.
        session: SessionId,
    },

    // --- People and conversations ----------------------------------------
    /// Look up a user by exact handle. → [`ServerMsg::UserFound`] or
    /// [`ServerMsg::UserNotFound`]
    SearchUser {
        /// Handle to resolve.
        handle: String,
    },
    /// Open (or fetch) a 1-1 DM with another user. → [`ServerMsg::DmOpened`]
    OpenDm {
        /// The other participant.
        user: UserId,
    },
    /// Create a group DM with several other users (and an optional name).
    /// → [`ServerMsg::DmOpened`]
    CreateGroup {
        /// Optional group name.
        name: Option<String>,
        /// The other members (the caller is added automatically).
        members: Vec<UserId>,
    },
    /// Rename a group. → [`ServerMsg::DmOpened`]
    RenameGroup {
        /// The group.
        dm: DmId,
        /// The new name (`None` or empty clears it).
        name: Option<String>,
    },
    /// Add someone to a group. → [`ServerMsg::DmOpened`]
    AddToGroup {
        /// The group.
        dm: DmId,
        /// Who to add.
        user: UserId,
    },
    /// Leave a group. → [`ServerMsg::Done`]
    LeaveGroup {
        /// The group.
        dm: DmId,
    },

    // --- Messages --------------------------------------------------------
    /// Send a message to a DM or channel. → [`ServerMsg::Message`]
    SendMessage {
        /// Target conversation.
        target: MessageTarget,
        /// Message text.
        body: String,
        /// Attachments (each hash must have been offered+unlocked first).
        attachments: Vec<Attachment>,
        /// The message this one answers, if any.
        reply_to: Option<MessageId>,
    },
    /// Edit one's own message. → [`ServerMsg::MessageEdited`]
    EditMessage {
        /// The message.
        message: MessageId,
        /// Its new text.
        body: String,
    },
    /// Delete one's own message, or anyone's with `MANAGE_MESSAGES`.
    /// → [`ServerMsg::MessageDeleted`]
    DeleteMessage {
        /// The message.
        message: MessageId,
    },
    /// Request a page of history, older than `before` (or the latest).
    /// → [`ServerMsg::HistoryPage`]
    History {
        /// Target conversation.
        target: MessageTarget,
        /// Return messages with id strictly below this, or latest if `None`.
        before: Option<MessageId>,
        /// Maximum messages to return (server clamps).
        limit: u16,
    },
    /// Record how far the user has read. → [`ServerMsg::Done`]
    MarkRead {
        /// The conversation.
        target: MessageTarget,
        /// The newest message seen.
        up_to: MessageId,
    },
    /// Tell the others the user is typing. → [`ServerMsg::Done`]
    Typing {
        /// The conversation.
        target: MessageTarget,
    },

    // --- Attachments -----------------------------------------------------
    /// Begin attaching a file identified by its content hash.
    /// → [`ServerMsg::AttachNeedUpload`] (new content) or
    /// [`ServerMsg::AttachChallenge`] (already stored — prove you hold it, so
    /// the dedup "skip" is not an existence oracle, §3).
    AttachOffer {
        /// Content address (BLAKE3-256 hex).
        hash: String,
        /// Size in bytes.
        size: u64,
    },
    /// Answer a possession challenge with the raw content bytes of the
    /// requested window. → [`ServerMsg::AttachReady`]
    AttachProof {
        /// The blob being proven.
        hash: String,
        /// The content bytes at the challenged `[offset, offset+len)`.
        window: Vec<u8>,
    },
    /// Upload a small blob inline (up to [`MAX_INLINE_ATTACHMENT`]); larger ones
    /// use the data stream [`ServerMsg::AttachNeedUpload`] authorises.
    /// → [`ServerMsg::AttachReady`]
    AttachUpload {
        /// Content address the bytes must hash to.
        hash: String,
        /// The whole content.
        bytes: Vec<u8>,
    },
    /// Download an attachment of a message the caller can see.
    /// → [`ServerMsg::AttachStream`], then the bytes on a data stream.
    AttachFetch {
        /// The message carrying it.
        message: MessageId,
        /// Which attachment.
        hash: String,
    },

    // --- Servers ---------------------------------------------------------
    /// List the servers (guilds) the user belongs to. → [`ServerMsg::ServerList`]
    ListServers,
    /// Create a server; the caller becomes owner. → [`ServerMsg::ServerCreated`]
    CreateServer {
        /// Server name.
        name: String,
    },
    /// Everything needed to draw one server. → [`ServerMsg::ServerState`]
    OpenServer {
        /// The server.
        server: ServerId,
    },
    /// Rename a server (needs `MANAGE_SERVER`). → [`ServerMsg::Done`]
    RenameServer {
        /// The server.
        server: ServerId,
        /// The new name.
        name: String,
    },
    /// Delete a server and everything in it (owner only). → [`ServerMsg::Done`]
    DeleteServer {
        /// The server.
        server: ServerId,
    },
    /// Leave a server (the owner must transfer or delete it instead).
    /// → [`ServerMsg::Done`]
    LeaveServer {
        /// The server.
        server: ServerId,
    },
    /// Hand a server over to another member (owner only). → [`ServerMsg::Done`]
    TransferServer {
        /// The server.
        server: ServerId,
        /// The new owner.
        to: UserId,
    },
    /// Create a channel in a server (needs `MANAGE_CHANNELS`).
    /// → [`ServerMsg::ChannelCreated`]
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
    /// Change a channel (needs `MANAGE_CHANNELS`). → [`ServerMsg::Done`]
    UpdateChannel {
        /// The channel.
        channel: ChannelId,
        /// New name.
        name: String,
        /// New topic.
        topic: String,
        /// New position among the server's channels.
        position: i32,
    },
    /// Delete a channel and its messages (needs `MANAGE_CHANNELS`).
    /// → [`ServerMsg::Done`]
    DeleteChannel {
        /// The channel.
        channel: ChannelId,
    },
    /// List the channels the caller may view. → [`ServerMsg::ChannelList`]
    ListChannels {
        /// The server.
        server: ServerId,
    },
    /// Create a role in a server (needs `MANAGE_ROLES`).
    /// → [`ServerMsg::RoleCreated`]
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
    /// Change a role below one's own (needs `MANAGE_ROLES`).
    /// → [`ServerMsg::Done`]
    UpdateRole {
        /// The role.
        role: RoleId,
        /// New name (ignored for `@everyone`).
        name: String,
        /// New colour.
        color: u32,
        /// New permission bits.
        permissions: Permissions,
        /// New position in the hierarchy (ignored for `@everyone`, which is
        /// always 0); must stay below the caller's own highest role.
        position: i32,
    },
    /// Delete a role below one's own (needs `MANAGE_ROLES`).
    /// → [`ServerMsg::Done`]
    DeleteRole {
        /// The role.
        role: RoleId,
    },
    /// List a server's roles (needs membership). → [`ServerMsg::RoleList`]
    ListRoles {
        /// The server.
        server: ServerId,
    },
    /// Give a role to a member (needs `MANAGE_ROLES`).
    /// → [`ServerMsg::RoleAssigned`]
    AssignRole {
        /// Owning server.
        server: ServerId,
        /// Target member.
        member: UserId,
        /// Role to add.
        role: RoleId,
    },
    /// Take a role away from a member (needs `MANAGE_ROLES`).
    /// → [`ServerMsg::Done`]
    UnassignRole {
        /// Owning server.
        server: ServerId,
        /// Target member.
        member: UserId,
        /// Role to remove.
        role: RoleId,
    },
    /// List a server's members (needs membership). → [`ServerMsg::MemberList`]
    ListMembers {
        /// The server.
        server: ServerId,
    },
    /// Set a member's nickname: one's own, or anyone below with
    /// `MANAGE_SERVER`. → [`ServerMsg::Done`]
    SetNickname {
        /// The server.
        server: ServerId,
        /// Whose nickname.
        member: UserId,
        /// The nickname (`None` clears it).
        nickname: Option<String>,
    },
    /// Remove a member (needs `KICK_MEMBERS` and a higher role).
    /// → [`ServerMsg::Done`]
    KickMember {
        /// The server.
        server: ServerId,
        /// Who.
        member: UserId,
    },
    /// Ban a user, member or not (needs `BAN_MEMBERS` and a higher role).
    /// → [`ServerMsg::Done`]
    BanMember {
        /// The server.
        server: ServerId,
        /// Who.
        member: UserId,
        /// Why (may be empty).
        reason: String,
    },
    /// Lift a ban (needs `BAN_MEMBERS`). → [`ServerMsg::Done`]
    UnbanMember {
        /// The server.
        server: ServerId,
        /// Who.
        user: UserId,
    },
    /// List a server's bans (needs `BAN_MEMBERS`). → [`ServerMsg::BanList`]
    ListBans {
        /// The server.
        server: ServerId,
    },
    /// Create an invite code (needs `MANAGE_SERVER`).
    /// → [`ServerMsg::InviteCreated`]
    CreateInvite {
        /// The server.
        server: ServerId,
        /// Lifetime in seconds (`None` = never expires).
        expires_in_secs: Option<u64>,
        /// How many joins it allows (`None` = unlimited).
        max_uses: Option<u32>,
    },
    /// List a server's live invites (needs `MANAGE_SERVER`).
    /// → [`ServerMsg::InviteList`]
    ListInvites {
        /// The server.
        server: ServerId,
    },
    /// Revoke an invite (needs `MANAGE_SERVER`). → [`ServerMsg::Done`]
    RevokeInvite {
        /// The server.
        server: ServerId,
        /// The code.
        code: String,
    },
    /// Join a server via an invite code. → [`ServerMsg::JoinedServer`]
    JoinInvite {
        /// The invite code.
        code: String,
    },
    /// Create or replace a per-channel permission override (requires
    /// `MANAGE_ROLES` in that channel; cannot touch bits the caller lacks).
    /// → [`ServerMsg::ChannelPermissions`]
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
    /// → [`ServerMsg::ChannelPermissions`]
    ClearChannelPermissions {
        /// The channel.
        channel: ChannelId,
        /// Whose override to remove.
        target: OverrideTarget,
    },
    /// List a channel's permission overrides.
    /// → [`ServerMsg::ChannelPermissions`]
    ListChannelPermissions {
        /// The channel.
        channel: ChannelId,
    },

    // --- Calls -----------------------------------------------------------
    /// Join (or start) the call of a voice channel or direct conversation; the
    /// media plane then carries audio datagrams. → [`ServerMsg::VoiceState`]
    JoinVoice {
        /// Where the call takes place.
        target: MessageTarget,
    },
    /// Leave the current call. → [`ServerMsg::VoiceLeft`]
    LeaveVoice,
    /// Mute or unmute self in the current call. → [`ServerMsg::Done`]
    SetMute {
        /// Whether the microphone is muted.
        muted: bool,
    },
    /// Start or stop publishing a video source in the current call. The media
    /// plane then carries the video datagrams. → [`ServerMsg::Done`]
    SetVideo {
        /// Which source to toggle.
        source: VideoSource,
        /// Whether it is now being shared.
        on: bool,
    },
    /// Start or stop receiving someone's video. Video is forwarded only to those
    /// who watch it. → [`ServerMsg::Done`]
    WatchVideo {
        /// Whose video.
        user: UserId,
        /// Which source.
        source: VideoSource,
        /// Whether to receive it.
        on: bool,
    },
    /// Ask a publisher for a self-contained frame, when what was lost cannot be
    /// recovered. → [`ServerMsg::Done`]
    RequestKeyframe {
        /// Whose video.
        user: UserId,
        /// Which source.
        source: VideoSource,
    },
    /// Ask for video packets that did not arrive, by number. The server sends
    /// again those it saw, and asks the publisher for the others.
    /// → [`ServerMsg::Done`]
    ResendVideo {
        /// Whose video.
        user: UserId,
        /// Which source.
        source: VideoSource,
        /// The missing packets, at most [`MAX_RESEND`].
        packets: Vec<u16>,
    },

    /// Liveness/keepalive. → [`ServerMsg::Pong`]
    Ping,
}

impl ClientMsg {
    /// Whether this message may be acted upon while the TLS handshake is still
    /// completing (0-RTT early data).
    ///
    /// Early data is the one part of a TLS 1.3 connection an eavesdropper could
    /// record and send again. The server already accepts each resumption ticket
    /// only once, which defeats replays; as a second barrier, only requests that
    /// **read** are processed early. Anything that changes state waits for the
    /// handshake to finish.
    #[must_use]
    pub fn is_replay_safe(&self) -> bool {
        matches!(
            self,
            ClientMsg::Hello
                | ClientMsg::Ping
                | ClientMsg::ResumeSession { .. }
                | ClientMsg::Sync
                | ClientMsg::ListServers
                | ClientMsg::OpenServer { .. }
                | ClientMsg::ListChannels { .. }
                | ClientMsg::ListRoles { .. }
                | ClientMsg::ListMembers { .. }
                | ClientMsg::History { .. }
        )
    }
}

/// Messages sent by the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMsg {
    // --- Generic replies -------------------------------------------------
    /// The request succeeded and has nothing more to say.
    Done,
    /// The request failed.
    Error {
        /// Stable error class.
        code: ErrorCode,
        /// Human-readable detail, in French (not for machine logic).
        detail: String,
    },
    /// Keepalive reply.
    Pong,

    // --- Before login ----------------------------------------------------
    /// What this server is.
    Welcome {
        /// The server's self-description.
        info: ServerInfo,
    },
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
    /// A resumed session's owner.
    SessionResumed {
        /// The authenticated user's profile.
        user: UserProfile,
    },

    // --- Account ---------------------------------------------------------
    /// The home screen.
    Synced {
        /// The user's own profile.
        user: UserProfile,
        /// Whether TOTP is active on the account.
        totp_enabled: bool,
        /// Servers the user belongs to.
        servers: Vec<GuildSummary>,
        /// The user's direct conversations, most recent first.
        dms: Vec<DmSummary>,
        /// Read state of every conversation holding something unread, and of
        /// every conversation ever read.
        reads: Vec<ReadState>,
        /// Which people the user shares a DM or server with are online.
        online: Vec<UserId>,
        /// Calls in progress in the user's direct conversations.
        calls: Vec<CallInfo>,
        /// For each server with unread channels, which channels belong to it
        /// (so a server can be marked before it is opened).
        channel_servers: Vec<(ChannelId, ServerId)>,
    },
    /// Enrollment challenge: show the URI as a QR/secret in an authenticator.
    TotpEnrollChallenge {
        /// Base32 TOTP secret.
        secret_b32: Secret,
        /// `otpauth://` provisioning URI.
        uri: Secret,
    },
    /// Enrollment confirmed; these one-time recovery codes are shown once.
    TotpEnrolled {
        /// One-time recovery codes (plaintext, shown once).
        recovery_codes: Vec<Secret>,
    },
    /// The password was changed.
    PasswordChanged,
    /// The account's sessions.
    SessionList {
        /// Sessions, most recently used first.
        sessions: Vec<SessionInfo>,
    },
    /// This session was ended from elsewhere; the connection closes next.
    SessionEnded,

    // --- People and conversations ----------------------------------------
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
    /// Someone the client knows changed their profile.
    UserUpdated {
        /// The new profile.
        user: UserProfile,
    },
    /// A direct conversation was opened, created or changed. Replaces whatever
    /// the client knew about it.
    DmOpened {
        /// The conversation.
        dm: DmSummary,
    },
    /// The user is no longer in a group.
    DmRemoved {
        /// The group.
        dm: DmId,
    },
    /// A presence change for a user the client shares a DM or server with.
    Presence {
        /// The user whose presence changed.
        user: UserId,
        /// New presence.
        presence: Presence,
    },

    // --- Messages --------------------------------------------------------
    /// A new message: the reply to its sender, an event for everyone else.
    Message {
        /// The message.
        msg: ChatMessage,
    },
    /// A message changed.
    MessageEdited {
        /// The message as it now is.
        msg: ChatMessage,
    },
    /// A message was deleted.
    MessageDeleted {
        /// The conversation.
        target: MessageTarget,
        /// The message.
        message: MessageId,
    },
    /// A page of history, newest-first within the page.
    HistoryPage {
        /// The conversation it belongs to.
        target: MessageTarget,
        /// The messages (at most the requested limit).
        messages: Vec<ChatMessage>,
        /// Whether older messages remain.
        more: bool,
        /// Profiles of every author in the page (some may have left).
        authors: Vec<UserProfile>,
    },
    /// The user read a conversation on another device.
    ReadUpdated {
        /// The new state.
        state: ReadState,
    },
    /// Someone is typing.
    UserTyping {
        /// The conversation.
        target: MessageTarget,
        /// Who.
        user: UserId,
    },

    // --- Attachments -----------------------------------------------------
    /// The offered blob is not stored: upload its bytes, inline with
    /// [`ClientMsg::AttachUpload`] or on a data stream carrying `ticket`.
    AttachNeedUpload {
        /// The blob awaited.
        hash: String,
        /// Authorises one upload stream.
        ticket: Ticket,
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
    /// An upload stream was refused or its content did not match.
    AttachFailed {
        /// The blob.
        hash: String,
        /// Why, in French.
        detail: String,
    },
    /// The requested attachment follows on a data stream carrying `ticket`.
    AttachStream {
        /// The blob.
        hash: String,
        /// Its size in bytes.
        size: u64,
        /// The ticket the stream will carry.
        ticket: Ticket,
    },

    // --- Servers ---------------------------------------------------------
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
    /// Everything about one server, as visible to the reader.
    ServerState {
        /// The snapshot.
        state: Box<ServerSnapshot>,
    },
    /// Something about a server's structure changed; ask for a new snapshot.
    ServerChanged {
        /// The server.
        server: ServerId,
    },
    /// The user is no longer in a server.
    ServerRemoved {
        /// The server.
        server: ServerId,
        /// Why.
        reason: RemovalReason,
    },
    /// Someone joined a server.
    MemberJoined {
        /// The server.
        server: ServerId,
        /// The new member.
        member: Member,
    },
    /// Someone is no longer in a server.
    MemberLeft {
        /// The server.
        server: ServerId,
        /// Who.
        user: UserId,
        /// Why.
        reason: RemovalReason,
    },
    /// A channel was created.
    ChannelCreated {
        /// The new channel.
        channel: Channel,
    },
    /// The channels of a server the caller may view.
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
    /// A server's bans.
    BanList {
        /// The server.
        server: ServerId,
        /// Who is banned.
        bans: Vec<BanInfo>,
    },
    /// An invite was created.
    InviteCreated {
        /// The server.
        server: ServerId,
        /// The opaque invite code.
        code: String,
    },
    /// A server's live invites.
    InviteList {
        /// The server.
        server: ServerId,
        /// The invites.
        invites: Vec<InviteInfo>,
    },
    /// The user joined a server.
    JoinedServer {
        /// The joined server.
        server: GuildSummary,
    },
    /// A channel's permission overrides.
    ChannelPermissions {
        /// The channel.
        channel: ChannelId,
        /// Its current overrides.
        overrides: Vec<ChannelOverride>,
    },

    // --- Calls -----------------------------------------------------------
    /// The current roster of a call: the reply to a join, and an event for
    /// everyone who can see the call on every change. Empty when it ends.
    VoiceState {
        /// Where the call takes place.
        target: MessageTarget,
        /// Everyone currently connected to it.
        participants: Vec<VoiceParticipant>,
    },
    /// This connection is no longer in a call.
    VoiceLeft {
        /// The call left (`None` if there was none).
        target: Option<MessageTarget>,
        /// Why.
        reason: CallEnd,
    },
    /// A viewer needs a self-contained frame: the publisher's encoder should
    /// produce one now.
    KeyframeNeeded {
        /// Which of the publisher's sources.
        source: VideoSource,
    },
    /// Video packets never reached the server: the publisher should send them
    /// again, if it still has them.
    ResendNeeded {
        /// Which of the publisher's sources.
        source: VideoSource,
        /// Their numbers.
        packets: Vec<u16>,
    },
}

impl ServerMsg {
    /// Shorthand for an error reply.
    #[must_use]
    pub fn error(code: ErrorCode, detail: impl Into<String>) -> Self {
        Self::Error {
            code,
            detail: detail.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_borrowed_frame_is_the_same_on_the_wire() {
        let msg = ServerMsg::error(ErrorCode::Invalid, "non");
        for re in [None, Some(7)] {
            let borrowed = crate::encode_payload(&ServerFrameRef { re, msg: &msg }).unwrap();
            let owned = crate::encode_payload(&ServerFrame {
                re,
                msg: msg.clone(),
            });
            assert_eq!(borrowed, owned.unwrap());
        }
    }
    use crate::{decode_control, encode_control, FrameDecoder, FrameKind};

    fn chat(id: MessageId, body: &str) -> ChatMessage {
        ChatMessage {
            id,
            target: MessageTarget::Dm(1),
            author: 7,
            body: body.into(),
            attachments: Vec::new(),
            created_unix_ms: 1_700_000_000_000,
            edited_unix_ms: None,
            reply_to: None,
        }
    }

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
            reply_to: Some(12),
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
            messages: vec![chat(5, "hi")],
            more: true,
            authors: vec![profile()],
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
            reply_to: None,
        };
        let framed = encode_control(&msg).unwrap();
        let mut d = FrameDecoder::new();
        d.push(&framed);
        let payload = d.next_frame().unwrap().unwrap().1;
        assert_eq!(decode_control::<ClientMsg>(&payload).unwrap(), msg);
    }

    #[test]
    fn envelopes_correlate_replies_with_requests() {
        let req = ClientFrame {
            id: 41,
            msg: ClientMsg::Ping,
        };
        let back: ClientFrame = decode_control(&postcard::to_stdvec(&req).unwrap()).unwrap();
        assert_eq!(back, req);
        for re in [Some(41), None] {
            let f = ServerFrame {
                re,
                msg: ServerMsg::Pong,
            };
            let back: ServerFrame = decode_control(&postcard::to_stdvec(&f).unwrap()).unwrap();
            assert_eq!(back, f);
        }
    }

    #[test]
    fn secrets_never_print_themselves() {
        let login = ClientMsg::Login {
            email: "a@b.c".into(),
            password: "hunter2-hunter2".into(),
            device: "pc".into(),
        };
        let shown = format!("{login:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        let grant = ServerMsg::LoginOk {
            session: SessionGrant {
                token: "deadbeef".into(),
                user: profile(),
            },
        };
        assert!(!format!("{grant:?}").contains("deadbeef"));
        // …but they do cross the wire intact.
        let back: ClientMsg = decode_control(&postcard::to_stdvec(&login).unwrap()).unwrap();
        assert_eq!(back, login);
    }

    #[test]
    fn every_permission_has_a_distinct_name_and_bit() {
        let named = Permissions::named();
        let union = named
            .iter()
            .fold(Permissions::empty(), |acc, (p, _)| acc.union(*p));
        assert_eq!(union, Permissions::all());
        assert_eq!(union.bits().count_ones() as usize, named.len());
        let mut names: Vec<&str> = named.iter().map(|(_, n)| *n).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), named.len());
    }

    #[test]
    fn early_data_never_changes_anything() {
        assert!(ClientMsg::Ping.is_replay_safe());
        assert!(ClientMsg::Hello.is_replay_safe());
        assert!(ClientMsg::ListServers.is_replay_safe());
        assert!(!ClientMsg::Logout.is_replay_safe());
        assert!(!ClientMsg::SendMessage {
            target: MessageTarget::Dm(1),
            body: "deux fois ?".into(),
            attachments: Vec::new(),
            reply_to: None,
        }
        .is_replay_safe());
        assert!(!ClientMsg::Login {
            email: "a@b.c".into(),
            password: "x".into(),
            device: String::new(),
        }
        .is_replay_safe());
    }
}
