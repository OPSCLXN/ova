//! The shared error type.
//!
//! Kept deliberately small for M0. Later milestones add variants (or dedicated
//! error enums in the crates that own those failure modes) rather than turning
//! this into a god-enum.

/// The crate-wide result alias.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors surfaced by the terminal and UI layers.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An underlying I/O failure (terminal reads/writes, etc.).
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// A terminal / platform failure (raw mode, console API, …).
    #[error("terminal error: {0}")]
    Terminal(String),
}

impl Error {
    /// Build a [`Error::Terminal`] from anything string-like.
    pub fn terminal(msg: impl Into<String>) -> Self {
        Self::Terminal(msg.into())
    }
}
