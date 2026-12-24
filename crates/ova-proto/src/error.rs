//! Protocol errors: framing violations and (de)serialization failures.

/// An error from framing or message (de)serialization.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    /// A frame declared a length over the receiver's limit (at most
    /// [`crate::MAX_FRAME_LEN`]) — refused before allocating, to bound memory
    /// against a hostile peer.
    #[error("frame length {0} exceeds the limit")]
    FrameTooLong(u32),

    /// A frame's declared length is too small to even contain the header fields.
    #[error("frame length {0} is below the minimum header size")]
    FrameTooShort(u32),

    /// The frame's protocol version is not one this build speaks.
    #[error("unsupported protocol version {0}")]
    UnsupportedVersion(u16),

    /// The frame's kind field is not a known [`crate::FrameKind`].
    #[error("unknown frame kind {0}")]
    UnknownKind(u16),

    /// Payload (de)serialization failed.
    #[error("payload codec error: {0}")]
    Codec(#[from] postcard::Error),
}
