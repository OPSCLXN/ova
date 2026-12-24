//! What the system has, and what goes wrong with it.

/// A microphone, speakers, a camera or a screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// What the system calls it.
    pub id: String,
    /// What a person calls it.
    pub name: String,
}
