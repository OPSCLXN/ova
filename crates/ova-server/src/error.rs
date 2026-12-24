//! Server-side error type.

/// Errors that can surface while running the server.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// Database failure.
    #[error(transparent)]
    Db(#[from] crate::db::DbError),

    /// Transport failure.
    #[error(transparent)]
    Net(#[from] ova_net::NetError),

    /// Cryptographic auth failure.
    #[error("auth error: {0}")]
    Auth(#[from] ova_auth::AuthError),

    /// I/O failure (e.g. reading the key file).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// Content-addressed store failure.
    #[error(transparent)]
    Store(#[from] ova_store::StoreError),

    /// The system took the server's socket away: nobody can reach it any more.
    #[error("le système a fermé la prise réseau du serveur")]
    SocketLost,

    /// Anything else, with context.
    #[error("{0}")]
    Other(String),
}
