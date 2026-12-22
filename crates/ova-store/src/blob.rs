//! The content-addressed blob store.
//!
//! A blob's key is the BLAKE3-256 of its bytes (lowercase hex). Identical
//! content therefore lands at the same path and is stored once; messages
//! reference the hash. Writes are **hash-verified** (a byte that doesn't match
//! its claimed hash is rejected) and atomic (temp file + rename). Reclamation is
//! a [`BlobStore::sweep`] over a live set (the server's refcounted `Blob` rows
//! decide what is live). The upload "skip" is gated by a
//! [proof of possession](BlobStore::issue_challenge) so a caller cannot learn
//! whether a blob exists without already holding its content (§3 "oracle").

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rand::Rng;

/// A blob key: the lowercase hex BLAKE3-256 of the content (64 chars).
pub type Hash = String;

/// Number of content bytes a possession challenge asks for.
const CHALLENGE_LEN: u64 = 64;

/// Errors from the blob store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Filesystem error.
    #[error("io: {0}")]
    Io(#[from] io::Error),
    /// The supplied bytes did not hash to the claimed key.
    #[error("content hash mismatch: expected {expected}, got {actual}")]
    HashMismatch {
        /// The claimed hash.
        expected: Hash,
        /// The hash actually computed from the bytes.
        actual: Hash,
    },
    /// No blob is stored under this hash.
    #[error("blob not found: {0}")]
    NotFound(Hash),
    /// The hash is not a 64-char hex string.
    #[error("invalid hash: {0}")]
    InvalidHash(String),
}

/// A proof-of-possession challenge: return the content bytes in
/// `[offset, offset + len)`. Only a holder of the content can answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Challenge {
    /// Start offset into the blob.
    pub offset: u64,
    /// Number of bytes requested.
    pub len: u64,
}

/// A content-addressed blob store rooted at a directory.
#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
}

impl BlobStore {
    /// Open (creating as needed) a store rooted at `root`.
    ///
    /// # Errors
    /// If the base directories cannot be created.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        fs::create_dir_all(root.join("blobs"))?;
        fs::create_dir_all(root.join("tmp"))?;
        Ok(Self { root })
    }

    /// The BLAKE3 hex of `data` — the key it would be stored under.
    #[must_use]
    pub fn hash_bytes(data: &[u8]) -> Hash {
        blake3::hash(data).to_hex().to_string()
    }

    fn validate(hash: &str) -> Result<(), StoreError> {
        if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(())
        } else {
            Err(StoreError::InvalidHash(hash.to_string()))
        }
    }

    /// The on-disk path for `hash`: `root/blobs/<aa>/<bb>/<hash>`.
    ///
    /// # Errors
    /// If `hash` is not a valid 64-char hex string.
    pub fn path_for(&self, hash: &str) -> Result<PathBuf, StoreError> {
        Self::validate(hash)?;
        Ok(self
            .root
            .join("blobs")
            .join(&hash[0..2])
            .join(&hash[2..4])
            .join(hash))
    }

    /// Whether a blob is stored under `hash`.
    #[must_use]
    pub fn exists(&self, hash: &str) -> bool {
        self.path_for(hash).is_ok_and(|p| p.is_file())
    }

    /// Store `data`, verifying its hash equals `expected`. Atomic and
    /// idempotent (storing the same content twice is a no-op).
    ///
    /// # Errors
    /// [`StoreError::HashMismatch`] if the bytes don't match `expected`;
    /// [`StoreError::InvalidHash`] / [`StoreError::Io`] otherwise.
    pub fn write(&self, expected: &str, data: &[u8]) -> Result<(), StoreError> {
        Self::validate(expected)?;
        let actual = Self::hash_bytes(data);
        if actual != expected {
            return Err(StoreError::HashMismatch {
                expected: expected.to_string(),
                actual,
            });
        }
        let path = self.path_for(expected)?;
        if path.is_file() {
            return Ok(()); // already stored (content-addressed: identical bytes)
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self.root.join("tmp").join(format!(
            "{expected}.{}.{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::write(&tmp, data)?;
        // rename is atomic within a filesystem; both paths are under `root`.
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Read a whole blob.
    ///
    /// # Errors
    /// [`StoreError::NotFound`] if absent.
    pub fn read_all(&self, hash: &str) -> Result<Vec<u8>, StoreError> {
        let path = self.path_for(hash)?;
        fs::read(&path).map_err(|e| self.map_missing(e, hash))
    }

    /// The size in bytes of a stored blob.
    ///
    /// # Errors
    /// [`StoreError::NotFound`] if absent.
    pub fn size(&self, hash: &str) -> Result<u64, StoreError> {
        let path = self.path_for(hash)?;
        fs::metadata(&path)
            .map(|m| m.len())
            .map_err(|e| self.map_missing(e, hash))
    }

    /// Delete a blob (idempotent: absent is success).
    ///
    /// # Errors
    /// On a filesystem error other than "not found".
    pub fn remove(&self, hash: &str) -> Result<(), StoreError> {
        let path = self.path_for(hash)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Delete every stored blob whose hash is **not** in `live`. Returns how
    /// many were removed. (Grace-period handling lives in the caller, which
    /// decides the live set from refcounts.)
    ///
    /// # Errors
    /// On a filesystem error while scanning or deleting.
    pub fn sweep(&self, live: &HashSet<Hash>) -> Result<usize, StoreError> {
        let mut removed = 0;
        let blobs = self.root.join("blobs");
        for aa in read_subdirs(&blobs)? {
            for bb in read_subdirs(&aa)? {
                for entry in fs::read_dir(&bb)? {
                    let entry = entry?;
                    if !entry.file_type()?.is_file() {
                        continue;
                    }
                    let keep = entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| live.contains(name));
                    if !keep {
                        fs::remove_file(entry.path())?;
                        removed += 1;
                    }
                }
            }
        }
        Ok(removed)
    }

    /// Issue a proof-of-possession challenge for a stored blob: a random window
    /// of its content the caller must echo back to prove it holds the bytes.
    ///
    /// # Errors
    /// [`StoreError::NotFound`] if the blob is absent.
    pub fn issue_challenge(&self, hash: &str) -> Result<Challenge, StoreError> {
        let size = self.size(hash)?;
        if size == 0 {
            return Ok(Challenge { offset: 0, len: 0 });
        }
        let len = CHALLENGE_LEN.min(size);
        let max_offset = size - len;
        let offset = if max_offset == 0 {
            0
        } else {
            rand::thread_rng().gen_range(0..=max_offset)
        };
        Ok(Challenge { offset, len })
    }

    /// Verify a possession `response` (the content bytes at the challenged
    /// window) against the stored blob, comparing in constant time. A caller
    /// that only knows the hash (not the content) cannot produce a valid
    /// response, so this gates the upload "skip" without leaking existence.
    #[must_use]
    pub fn verify_possession(&self, hash: &str, challenge: Challenge, response: &[u8]) -> bool {
        if response.len() as u64 != challenge.len {
            return false;
        }
        match self.read_range(hash, challenge.offset, challenge.len) {
            // BLAKE3 Hash equality is constant-time.
            Ok(expected) => blake3::hash(&expected) == blake3::hash(response),
            Err(_) => false,
        }
    }

    fn read_range(&self, hash: &str, offset: u64, len: u64) -> Result<Vec<u8>, StoreError> {
        use std::io::{Read, Seek, SeekFrom};
        let path = self.path_for(hash)?;
        let mut f = fs::File::open(&path).map_err(|e| self.map_missing(e, hash))?;
        f.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; usize::try_from(len).unwrap_or(usize::MAX)];
        f.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn map_missing(&self, e: io::Error, hash: &str) -> StoreError {
        if e.kind() == io::ErrorKind::NotFound {
            StoreError::NotFound(hash.to_string())
        } else {
            StoreError::Io(e)
        }
    }
}

/// The immediate subdirectories of `dir` (empty if `dir` is absent).
fn read_subdirs(dir: &Path) -> Result<Vec<PathBuf>, StoreError> {
    let mut out = Vec::new();
    match fs::read_dir(dir) {
        Ok(rd) => {
            for e in rd {
                let e = e?;
                if e.file_type()?.is_dir() {
                    out.push(e.path());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway store in a unique temp directory, removed on drop.
    struct TempStore {
        store: BlobStore,
        root: PathBuf,
    }
    impl TempStore {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("ova-store-test-{}", rand::random::<u64>()));
            let store = BlobStore::open(&root).unwrap();
            Self { store, root }
        }
    }
    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn stores_once_and_reads_back() {
        let t = TempStore::new();
        let data = b"the quick brown fox";
        let h = BlobStore::hash_bytes(data);
        assert!(!t.store.exists(&h));
        t.store.write(&h, data).unwrap();
        assert!(t.store.exists(&h));
        // Idempotent re-store of identical content.
        t.store.write(&h, data).unwrap();
        assert_eq!(t.store.read_all(&h).unwrap(), data);
        // Path layout: .../blobs/aa/bb/<hash>.
        let p = t.store.path_for(&h).unwrap();
        assert!(p.ends_with(&h));
        assert!(p
            .to_string_lossy()
            .contains(&format!("blobs/{}/{}/", &h[0..2], &h[2..4])));
    }

    #[test]
    fn rejects_bytes_that_do_not_match_the_hash() {
        let t = TempStore::new();
        let wrong = BlobStore::hash_bytes(b"something else");
        let err = t.store.write(&wrong, b"actual bytes").unwrap_err();
        assert!(matches!(err, StoreError::HashMismatch { .. }), "{err:?}");
        assert!(!t.store.exists(&wrong));
    }

    #[test]
    fn invalid_hash_is_rejected() {
        let t = TempStore::new();
        assert!(matches!(
            t.store.path_for("nothex"),
            Err(StoreError::InvalidHash(_))
        ));
        assert!(matches!(
            t.store.read_all("zz"),
            Err(StoreError::InvalidHash(_))
        ));
    }

    #[test]
    fn unknown_blob_is_not_found() {
        let t = TempStore::new();
        let h = BlobStore::hash_bytes(b"never stored");
        assert!(matches!(t.store.read_all(&h), Err(StoreError::NotFound(_))));
    }

    #[test]
    fn possession_proof_needs_the_content() {
        let t = TempStore::new();
        // A blob large enough for a meaningful window.
        let data: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let h = BlobStore::hash_bytes(&data);
        t.store.write(&h, &data).unwrap();

        let ch = t.store.issue_challenge(&h).unwrap();
        assert_eq!(ch.len, CHALLENGE_LEN);
        // A holder of the content answers correctly.
        let good = &data[ch.offset as usize..(ch.offset + ch.len) as usize];
        assert!(t.store.verify_possession(&h, ch, good));
        // Someone with only the hash cannot: wrong bytes / wrong length fail.
        assert!(!t
            .store
            .verify_possession(&h, ch, &vec![0u8; ch.len as usize]));
        assert!(!t.store.verify_possession(&h, ch, b"short"));
    }

    #[test]
    fn sweep_removes_unreferenced_blobs() {
        let t = TempStore::new();
        let keep = b"keep me".to_vec();
        let drop_it = b"garbage-collect me".to_vec();
        let hk = BlobStore::hash_bytes(&keep);
        let hd = BlobStore::hash_bytes(&drop_it);
        t.store.write(&hk, &keep).unwrap();
        t.store.write(&hd, &drop_it).unwrap();

        let mut live = HashSet::new();
        live.insert(hk.clone());
        assert_eq!(t.store.sweep(&live).unwrap(), 1);
        assert!(t.store.exists(&hk));
        assert!(!t.store.exists(&hd));
        // Sweeping again removes nothing.
        assert_eq!(t.store.sweep(&live).unwrap(), 0);
    }

    #[test]
    fn remove_is_idempotent() {
        let t = TempStore::new();
        let h = BlobStore::hash_bytes(b"x");
        t.store.write(&h, b"x").unwrap();
        t.store.remove(&h).unwrap();
        t.store.remove(&h).unwrap(); // absent now: still Ok
        assert!(!t.store.exists(&h));
    }
}
