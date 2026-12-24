//! `ova-proto` — the Ova wire protocol, shared by client and server.
//!
//! Two layers, matching the brief's "framing is ours, serialization is rented":
//!
//! - [`frame`]: a length-delimited binary **framing** over a reliable byte
//!   stream — `[u32 len][u16 ver][u16 kind][payload]`, big-endian, bounded
//!   against DoS. This is a hot path, so it is written by hand.
//! - [`message`]: the **message catalogue** ([`ClientMsg`] / [`ServerMsg`]) and
//!   its request/reply contract, over the shared value types of [`types`];
//!   (de)serialized with `postcard` — a small, fast format we rent rather than
//!   reinvent.
//!
//! Control-plane messages travel as [`FrameKind::Control`] frames whose payload
//! is a postcard-encoded message. [`encode_control`] / [`decode_control`] tie
//! the two layers together. The media plane uses QUIC datagrams and files use
//! raw data streams; neither goes through this framing.
#![forbid(unsafe_code)]

pub mod error;
pub mod frame;
pub mod mention;
pub mod message;
pub mod types;

pub use error::ProtoError;
pub use frame::{FrameDecoder, FrameKind, MAX_FRAME_LEN, PROTOCOL_VERSION};
pub use mention::{mention_ranges, mentions};
pub use message::{
    CallEnd, ClientFrame, ClientMsg, ErrorCode, RemovalReason, Secret, ServerFrame, ServerFrameRef,
    ServerMsg, MAX_INLINE_ATTACHMENT, MAX_RESEND,
};
pub use types::{
    Attachment, BanInfo, CallInfo, Channel, ChannelId, ChannelKind, ChannelOverride, ChatMessage,
    DmId, DmSummary, GuildSummary, InviteInfo, Member, MessageId, MessageTarget, OverrideTarget,
    Permissions, Presence, ReadState, Role, RoleId, ServerId, ServerInfo, ServerSnapshot,
    SessionGrant, SessionId, SessionInfo, Ticket, UserId, UserProfile, VideoSource,
    VoiceParticipant,
};

use serde::{de::DeserializeOwned, Serialize};

/// Serialize a control message **body** (postcard), *without* framing.
///
/// Use this when the transport frames separately — e.g. `ova-net`'s control
/// stream, which length-delimits each body itself. Pairs with [`decode_payload`].
///
/// # Errors
/// If the message cannot be serialized.
pub fn encode_payload<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtoError> {
    Ok(postcard::to_stdvec(msg)?)
}

/// Deserialize a control message body produced by [`encode_payload`] (also the
/// payload carried inside a [`FrameKind::Control`] frame).
///
/// # Errors
/// If the body cannot be deserialized into `T`.
pub fn decode_payload<T: DeserializeOwned>(payload: &[u8]) -> Result<T, ProtoError> {
    Ok(postcard::from_bytes(payload)?)
}

/// Encode a control message into a complete, **framed**, ready-to-send byte
/// vector (`[len][ver][kind][body]`), for writing to a raw byte stream that
/// does no framing of its own. Pairs with a [`FrameDecoder`] + [`decode_payload`].
///
/// # Errors
/// If the message cannot be serialized.
pub fn encode_control<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtoError> {
    let payload = encode_payload(msg)?;
    let mut out = Vec::with_capacity(payload.len() + 8);
    frame::encode(FrameKind::Control, &payload, &mut out);
    Ok(out)
}

/// Decode a control-frame payload into a typed message (alias of
/// [`decode_payload`], named for symmetry with [`encode_control`]).
///
/// # Errors
/// If the payload cannot be deserialized into `T`.
pub fn decode_control<T: DeserializeOwned>(payload: &[u8]) -> Result<T, ProtoError> {
    decode_payload(payload)
}
