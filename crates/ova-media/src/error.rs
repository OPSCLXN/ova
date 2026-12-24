//! What can go wrong with sound and pictures, said so that it can be shown.

/// Why something cannot be heard or seen.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    /// It is damaged, or makes no sense.
    #[error("{0}")]
    Decode(String),
    /// A microphone, speakers, a camera or a screen cannot be used.
    #[error("{0}")]
    Device(String),
    /// It cannot be read or written.
    #[error("lecture impossible : {0}")]
    Io(#[from] std::io::Error),
    /// It is of a kind that is not dealt with here.
    #[error("non pris en charge : {0}")]
    Unsupported(&'static str),
}
