//! The Ova server binary.
//!
//! A single dev-friendly process: it persists its master key and self-signed
//! TLS identity under a state directory (so clients keep the same pin across
//! restarts), opens the SQLite database, and serves QUIC until Ctrl-C.
//!
//! Configuration is by environment variable, all optional:
//! - `OVA_ADDR`           — listen address (default `127.0.0.1:4433`)
//! - `OVA_STATE_DIR`      — key/cert/db directory (default `./ova-state`)
//! - `OVA_DB`             — database path (default `<state>/ova.db`)
//! - `OVA_ISSUER`         — TOTP issuer label (default `Ova`)
//! - `OVA_REQUIRE_EMAIL`  — require email verification before login (default on)
//! - `RUST_LOG`           — tracing filter (default `info`)

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use ova_auth::SecretKey;
use ova_net::{tls, Server};
use ova_server::{serve, Db, DevMailer, Hub, Mailer, ServerError, Service};
use ova_store::BlobStore;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), ServerError> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let addr: SocketAddr = env_or("OVA_ADDR", "127.0.0.1:4433")
        .parse()
        .map_err(|e| ServerError::Other(format!("OVA_ADDR invalide: {e}")))?;
    let state_dir = PathBuf::from(env_or("OVA_STATE_DIR", "./ova-state"));
    let db_path = std::env::var("OVA_DB")
        .unwrap_or_else(|_| state_dir.join("ova.db").to_string_lossy().into_owned());
    let issuer = env_or("OVA_ISSUER", "Ova");
    let require_verification = parse_bool(
        &std::env::var("OVA_REQUIRE_EMAIL").unwrap_or_default(),
        true,
    );

    std::fs::create_dir_all(&state_dir)?;

    let key = load_or_create_key(&state_dir.join("master.key"))?;
    let identity = load_or_create_identity(&state_dir)?;
    let db = Db::open(&db_path)?;
    let hub = Arc::new(Hub::new());
    let mailer: Arc<dyn Mailer> = Arc::new(DevMailer::new());
    let store = BlobStore::open(state_dir.join("blobs"))?;
    let service = Service::new(
        db,
        hub,
        mailer,
        store,
        key,
        issuer.as_str(),
        require_verification,
    );

    let server = Server::bind(addr, &identity)?;
    let local = server.local_addr()?;
    tracing::info!(
        %local,
        require_email = require_verification,
        pin = %state_dir.join("cert.der").display(),
        "Ova server listening (QUIC); clients pin the certificate DER"
    );

    tokio::select! {
        () = serve(server, service) => {}
        r = tokio::signal::ctrl_c() => {
            if let Err(e) = r {
                tracing::warn!("signal error: {e}");
            }
            tracing::info!("shutting down");
        }
    }
    Ok(())
}

/// An environment variable or a default.
fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// Parse a boolean-ish env value, with a default for empty/unset.
fn parse_bool(value: &str, default: bool) -> bool {
    match value.trim().to_ascii_lowercase().as_str() {
        "" => default,
        "0" | "false" | "no" | "off" => false,
        _ => true,
    }
}

/// Load the 32-byte master key, creating it (with tight permissions) if absent.
fn load_or_create_key(path: &Path) -> Result<SecretKey, ServerError> {
    if let Ok(bytes) = std::fs::read(path) {
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| ServerError::Other(format!("clé maître corrompue: {}", path.display())))?;
        return Ok(SecretKey::from_bytes(arr));
    }
    let key = SecretKey::generate();
    write_private(path, &key.to_bytes())?;
    tracing::info!(path = %path.display(), "generated new master key");
    Ok(key)
}

/// Load the TLS identity from `cert.der` + `key.der`, creating a fresh
/// self-signed one if either is missing.
fn load_or_create_identity(state_dir: &Path) -> Result<tls::DevIdentity, ServerError> {
    let cert_path = state_dir.join("cert.der");
    let key_path = state_dir.join("key.der");
    if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        return Ok(tls::DevIdentity::from_der(cert, key));
    }
    let id = tls::self_signed(vec!["localhost".to_string()])?;
    std::fs::write(&cert_path, id.pin())?;
    write_private(&key_path, &id.key_der_bytes())?;
    tracing::info!(cert = %cert_path.display(), "generated new self-signed TLS identity");
    Ok(id)
}

/// Write `bytes` to `path`, restricting to owner-only where the OS supports it.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), ServerError> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}
