//! What the server keeps on disk besides the database: its master key, its TLS
//! identity, and a lock so that only one server uses them at a time.

use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::Path;

use ova_auth::SecretKey;
use ova_net::{tls, Identity};

use crate::db::create_private;
use crate::ServerError;

/// The server's secrets.
#[derive(Debug)]
pub struct Keys {
    /// Encrypts second-factor secrets and authenticates e-mailed codes.
    pub master: SecretKey,
    /// What clients recognise the server by.
    pub identity: Identity,
}

impl Keys {
    /// Load the keys in `dir`, which a server already used.
    ///
    /// # Errors
    /// If it never did, or as for [`Self::load_or_create`].
    pub fn load(dir: &Path) -> Result<Self, ServerError> {
        if !dir.join("master.key").exists() {
            return Err(ServerError::Other(format!(
                "aucun serveur n'a encore démarré avec le dossier {} : démarrez-le d'abord",
                dir.display()
            )));
        }
        Self::load_or_create(dir)
    }

    /// Load the keys in `dir`, creating the directory and any missing key.
    ///
    /// # Errors
    /// If a key is damaged, or the directory cannot be used. A damaged key is
    /// never replaced: that would lock users out for good.
    pub fn load_or_create(dir: &Path) -> Result<Self, ServerError> {
        create_private_dir(dir)?;
        Ok(Self {
            master: master_key(&dir.join("master.key"))?,
            identity: identity(&dir.join("cert.der"), &dir.join("key.der"))?,
        })
    }
}

/// Held while a server uses a state directory.
#[derive(Debug)]
pub struct StateLock {
    _file: File,
}

impl StateLock {
    /// Claim `dir`.
    ///
    /// # Errors
    /// If another server is using it.
    pub fn acquire(dir: &Path) -> Result<Self, ServerError> {
        create_private_dir(dir)?;
        let file = File::create(dir.join("en-service.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(ServerError::Other(format!(
                "un autre ova-server utilise déjà {}",
                dir.display()
            ))),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn master_key(path: &Path) -> Result<SecretKey, ServerError> {
    if let Some(bytes) = read_if_present(path)? {
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| damaged(path))?;
        return Ok(SecretKey::from_bytes(bytes));
    }
    let key = SecretKey::generate();
    write_private(path, &key.to_bytes())?;
    Ok(key)
}

fn identity(cert_path: &Path, key_path: &Path) -> Result<Identity, ServerError> {
    match (read_if_present(cert_path)?, read_if_present(key_path)?) {
        (Some(cert), Some(key)) if !cert.is_empty() && !key.is_empty() => {
            Ok(Identity::from_der(cert, key))
        }
        (None, None) => {
            let id = tls::self_signed(vec!["ova".to_string()])?;
            write_private(key_path, &id.key_der_bytes())?;
            write_private(cert_path, &id.cert_der_bytes())?;
            Ok(id)
        }
        // Making a new identity would make every client raise the alarm.
        (Some(_), _) => Err(damaged(key_path)),
        (None, Some(_)) => Err(damaged(cert_path)),
    }
}

fn damaged(path: &Path) -> ServerError {
    ServerError::Other(format!(
        "{} est absent ou endommagé : restaurez-le depuis une sauvegarde",
        path.display()
    ))
}

fn read_if_present(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Write a secret where nobody else can read it.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = create_private(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let name = format!("ova-state-test-{}", ova_auth::token::generate_token());
            Self(std::env::temp_dir().join(name))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn keys_are_created_once_and_kept_private() {
        let dir = TempDir::new();
        let first = Keys::load_or_create(&dir.0).unwrap();
        let again = Keys::load_or_create(&dir.0).unwrap();
        assert_eq!(first.master.to_bytes(), again.master.to_bytes());
        assert_eq!(first.identity.fingerprint(), again.identity.fingerprint());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir.0), 0o700);
            for f in ["master.key", "key.der"] {
                assert_eq!(mode(&dir.0.join(f)), 0o600, "{f}");
            }
        }
    }

    #[test]
    fn a_damaged_key_is_reported_and_left_alone() {
        let dir = TempDir::new();
        Keys::load_or_create(&dir.0).unwrap();
        fs::write(dir.0.join("master.key"), b"court").unwrap();
        assert!(Keys::load_or_create(&dir.0).is_err());
        assert_eq!(fs::read(dir.0.join("master.key")).unwrap(), b"court");

        let dir = TempDir::new();
        Keys::load_or_create(&dir.0).unwrap();
        fs::remove_file(dir.0.join("key.der")).unwrap();
        assert!(Keys::load_or_create(&dir.0).is_err());
        assert!(!dir.0.join("key.der").exists());
    }

    #[test]
    fn two_servers_cannot_share_a_directory() {
        let dir = TempDir::new();
        let lock = StateLock::acquire(&dir.0).unwrap();
        assert!(StateLock::acquire(&dir.0).is_err());
        drop(lock);
        assert!(StateLock::acquire(&dir.0).is_ok());
    }
}
