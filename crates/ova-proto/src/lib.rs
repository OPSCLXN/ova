//! `ova-proto` — the Ova wire protocol, shared by client and server.
//!
//! Two layers, matching the brief's "framing is ours, serialization is rented":
//!
//! - [`frame`]: a length-delimited binary **framing** over a reliable byte
//!   stream — `[u32 len][u16 ver][u16 kind][payload]`, big-endian, bounded
//!   against DoS. This is a hot path, so it is written by hand.
//! - [`message`]: the **message catalogue** ([`ClientMsg`] / [`ServerMsg`]) and
//!   shared value types, (de)serialized with `postcard` — a small, fast,
//!   self-describing-enough format we rent rather than reinvent.
//!
//! Control-plane messages travel as [`FrameKind::Control`] frames whose payload
//! is a postcard-encoded message. [`encode_control`] / [`decode_control`] tie
//! the two layers together. The media plane (M5) uses QUIC datagrams, not this
//! stream framing.
#![forbid(unsafe_code)]

pub mod error;
pub mod frame;
pub mod message;

pub use error::ProtoError;
pub use frame::{FrameDecoder, FrameKind, MAX_FRAME_LEN, PROTOCOL_VERSION};
pub use message::{
    ChatMessage, ClientMsg, DmId, ErrorCode, MessageId, Presence, ServerMsg, SessionGrant, UserId,
    UserProfile,
};

use serde::{de::DeserializeOwned, Serialize};

/// Encode a control message into a complete, framed, ready-to-send byte vector.
///
/// # Errors
/// If the message cannot be serialized.
pub fn encode_control<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtoError> {
    let payload = postcard::to_stdvec(msg)?;
    let mut out = Vec::with_capacity(payload.len() + 8);
    frame::encode(FrameKind::Control, &payload, &mut out);
    Ok(out)
}

/// Decode a control-frame payload into a typed message.
///
/// # Errors
/// If the payload cannot be deserialized into `T`.
pub fn decode_control<T: DeserializeOwned>(payload: &[u8]) -> Result<T, ProtoError> {
    Ok(postcard::from_bytes(payload)?)
}
