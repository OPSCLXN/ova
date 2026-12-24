//! The content-addressed blob store.
//!
//! Layout under the root directory:
//!
//! ```text
//! blobs/ab/cd/abcd…   one file per blob, named by the BLAKE3 hash of its content
//! tmp/                uploads in progress
//! ```
//!
//! A blob only ever appears under its final name complete and verified (written
//! to `tmp/`, hashed as it arrives, then renamed), so a crash or a lying client
//! can never leave a corrupt one. Large files are streamed in both directions,
//! never held in memory.
//!
//! The store does not know who refers to what: the database does, and
//! [`BlobStore::sweep`] deletes what it no longer mentions — sparing recent
//! files, which may belong to a message still being written.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rand::Rng;

/// A content address: 64 lowercase hex digits of BLAKE3-256.
pub type Hash = String;

/// Bytes requested by a possession challenge.
const CHALLENGE_LEN: u64 = 64;

/// Storage errors.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Filesystem failure.
    #[error("io: {0}")]
    Io(#[from] io::Error),
    /// The bytes received do not hash to the announced address.
    #[error("content hash mismatch: expected {expected}, got {actual}")]
    HashMismatch {
        /// What was announced.
        expected: Hash,
        /// What the content hashes to.
        actual: Hash,
    },
    /// The content is longer or shorter than announced.
    #[error("content size mismatch: {expected} bytes announced")]
    SizeMismatch {
        /// What was announced.
        expected: u64,
    },
    /// No such blob.
    #[error("blob not found: {0}")]
    NotFound(Hash),
    /// Not a content address.
    #[error("invalid hash: {0}")]
    InvalidHash(String),
    /// The configured storage limit would be exceeded.
    #[error("storage limit reached")]
    Full,
}

/// A proof-of-possession challenge: send back these bytes of the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Challenge {
    /// Where the window starts.
    pub offset: u64,
    /// How long it is.
    pub len: u64,
}

/// Create a directory, unless it exists, for its owner alone: what people send each other
/// is not for whoever else uses this computer.
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// A directory of content-addressed blobs. Cheap to clone; clones share it.
#[derive(Debug, Clone)]
pub struct BlobStore {
    root: Arc<PathBuf>,
    /// Bytes stored, uploads in progress included.
    used: Arc<AtomicU64>,
    limit: u64,
}

impl BlobStore {
    /// Open (or create) a store under `root`, without size limit.
    ///
    /// # Errors
    /// If the directories cannot be created or read.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Self::with_limit(root, u64::MAX)
    }

    /// Open (or create) a store under `root` that refuses to grow beyond
    /// `limit` bytes.
    ///
    /// # Errors
    /// If the directories cannot be created or read.
    pub fn with_limit(root: impl Into<PathBuf>, limit: u64) -> Result<Self, StoreError> {
        let root = root.into();
        create_private_dir(&root)?;
        create_private_dir(&root.join("blobs"))?;
        let tmp = root.join("tmp");
        // Nothing can still be uploading: these are leftovers of a crash.
        if tmp.is_dir() {
            for e in fs::read_dir(&tmp)? {
                let _ = fs::remove_file(e?.path());
            }
        }
        create_private_dir(&tmp)?;
        let store = Self {
            root: Arc::new(root),
            used: Arc::new(AtomicU64::new(0)),
            limit,
        };
        let mut used = 0;
        store.for_each_blob(|_, meta| {
            used += meta.len();
            Ok(())
        })?;
        store.used.store(used, Ordering::Relaxed);
        Ok(store)
    }

    /// Bytes stored.
    #[must_use]
    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    /// The content address of `data`.
    #[must_use]
    pub fn hash_bytes(data: &[u8]) -> Hash {
        blake3::hash(data).to_hex().to_string()
    }

    /// Whether `hash` is a well-formed content address.
    #[must_use]
    pub fn is_valid_hash(hash: &str) -> bool {
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    /// Where the blob `hash` is (or would be) stored.
    ///
    /// # Errors
    /// [`StoreError::InvalidHash`] if `hash` is malformed — which also rules out
    /// any path trickery.
    pub fn path_for(&self, hash: &str) -> Result<PathBuf, StoreError> {
        if !Self::is_valid_hash(hash) {
            return Err(StoreError::InvalidHash(hash.chars().take(80).collect()));
        }
        Ok(self
            .root
            .join("blobs")
            .join(&hash[0..2])
            .join(&hash[2..4])
            .join(hash))
    }

    /// Whether the blob is stored.
    #[must_use]
    pub fn exists(&self, hash: &str) -> bool {
        self.path_for(hash).is_ok_and(|p| p.is_file())
    }

    /// Start receiving a blob of `size` bytes that must hash to `expected`.
    ///
    /// # Errors
    /// If the hash is malformed, the store is full, or the disk refuses.
    pub fn begin(&self, expected: &str, size: u64) -> Result<BlobWriter, StoreError> {
        let path = self.path_for(expected)?;
        // Reserve the space first, so parallel uploads cannot overshoot.
        let before = self.used.fetch_add(size, Ordering::Relaxed);
        if before.saturating_add(size) > self.limit {
            self.used.fetch_sub(size, Ordering::Relaxed);
            return Err(StoreError::Full);
        }
        let tmp = self
            .root
            .join("tmp")
            .join(format!("{expected}.{:016x}", rand::random::<u64>()));
        let file = File::create_new(&tmp);
        // From here on, dropping the writer gives everything back.
        let mut writer = BlobWriter {
            store: self.clone(),
            expected: expected.to_string(),
            size,
            received: 0,
            hasher: blake3::Hasher::new(),
            file: None,
            tmp,
            path,
            kept: false,
        };
        writer.file = Some(file?);
        Ok(writer)
    }

    /// Store a small blob held in memory.
    ///
    /// # Errors
    /// See [`BlobStore::begin`] and [`BlobWriter::finish`].
    pub fn write(&self, expected: &str, data: &[u8]) -> Result<(), StoreError> {
        let mut w = self.begin(expected, data.len() as u64)?;
        w.write(data)?;
        w.finish()
    }

    /// Open a blob for reading, with its size.
    ///
    /// # Errors
    /// If it does not exist or cannot be read.
    pub fn open_blob(&self, hash: &str) -> Result<(File, u64), StoreError> {
        let path = self.path_for(hash)?;
        let file = File::open(path).map_err(|e| missing(e, hash))?;
        let size = file.metadata()?.len();
        Ok((file, size))
    }

    /// Read a whole blob into memory (small ones, tests).
    ///
    /// # Errors
    /// If it does not exist or cannot be read.
    pub fn read_all(&self, hash: &str) -> Result<Vec<u8>, StoreError> {
        let (mut file, _) = self.open_blob(hash)?;
        let mut out = Vec::new();
        file.read_to_end(&mut out)?;
        Ok(out)
    }

    /// A blob's size.
    ///
    /// # Errors
    /// If it does not exist.
    pub fn size(&self, hash: &str) -> Result<u64, StoreError> {
        let path = self.path_for(hash)?;
        Ok(fs::metadata(path).map_err(|e| missing(e, hash))?.len())
    }

    /// Restart a blob's grace period: someone is about to refer to it.
    ///
    /// # Errors
    /// If it does not exist.
    pub fn touch(&self, hash: &str) -> Result<(), StoreError> {
        let path = self.path_for(hash)?;
        let file = File::options()
            .append(true)
            .open(path)
            .map_err(|e| missing(e, hash))?;
        file.set_modified(SystemTime::now())?;
        Ok(())
    }

    /// Delete every blob not in `live` that has been left alone for `grace`.
    /// Returns how many were deleted.
    ///
    /// # Errors
    /// On a filesystem failure.
    pub fn sweep(&self, live: &HashSet<Hash>, grace: Duration) -> Result<usize, StoreError> {
        let now = SystemTime::now();
        let mut removed = 0;
        self.for_each_blob(|path, meta| {
            let named = path.file_name().and_then(|n| n.to_str());
            let kept = named.is_some_and(|n| live.contains(n));
            // A timestamp in the future counts as recent.
            let age = now
                .duration_since(meta.modified()?)
                .unwrap_or(Duration::ZERO);
            if !kept && age >= grace {
                fs::remove_file(path)?;
                self.used.fetch_sub(meta.len(), Ordering::Relaxed);
                removed += 1;
            }
            Ok(())
        })?;
        Ok(removed)
    }

    /// Challenge someone who claims to hold `hash` to prove it.
    ///
    /// # Errors
    /// If the blob does not exist.
    pub fn issue_challenge(&self, hash: &str) -> Result<Challenge, StoreError> {
        let size = self.size(hash)?;
        let len = CHALLENGE_LEN.min(size);
        let offset = rand::thread_rng().gen_range(0..=size - len);
        Ok(Challenge { offset, len })
    }

    /// Whether `response` is the challenged part of the blob.
    #[must_use]
    pub fn verify_possession(&self, hash: &str, challenge: Challenge, response: &[u8]) -> bool {
        if response.len() as u64 != challenge.len {
            return false;
        }
        match self.read_range(hash, challenge) {
            // Comparing hashes keeps the comparison constant-time.
            Ok(expected) => blake3::hash(&expected) == blake3::hash(response),
            Err(_) => false,
        }
    }

    fn read_range(&self, hash: &str, window: Challenge) -> Result<Vec<u8>, StoreError> {
        let (mut f, _) = self.open_blob(hash)?;
        f.seek(SeekFrom::Start(window.offset))?;
        let mut buf = vec![0u8; usize::try_from(window.len).unwrap_or(0)];
        f.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn for_each_blob(
        &self,
        mut f: impl FnMut(&Path, &fs::Metadata) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        for aa in entries(&self.root.join("blobs"))? {
            for bb in entries(&aa)? {
                for blob in entries(&bb)? {
                    let meta = fs::metadata(&blob)?;
                    if meta.is_file() {
                        f(&blob, &meta)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// A blob being received. Dropped before [`BlobWriter::finish`], it leaves
/// nothing behind.
#[derive(Debug)]
pub struct BlobWriter {
    store: BlobStore,
    expected: Hash,
    size: u64,
    received: u64,
    hasher: blake3::Hasher,
    file: Option<File>,
    tmp: PathBuf,
    path: PathBuf,
    kept: bool,
}

impl BlobWriter {
    /// Append a piece.
    ///
    /// # Errors
    /// If more than the announced size arrives, or the disk refuses.
    pub fn write(&mut self, piece: &[u8]) -> Result<(), StoreError> {
        self.received += piece.len() as u64;
        if self.received > self.size {
            return Err(StoreError::SizeMismatch {
                expected: self.size,
            });
        }
        self.hasher.update(piece);
        if let Some(file) = &mut self.file {
            file.write_all(piece)?;
        }
        Ok(())
    }

    /// Check the content and give the blob its final name.
    ///
    /// # Errors
    /// If the content is not what was announced, or the disk refuses.
    pub fn finish(mut self) -> Result<(), StoreError> {
        if self.received != self.size {
            return Err(StoreError::SizeMismatch {
                expected: self.size,
            });
        }
        let actual = self.hasher.finalize().to_hex().to_string();
        if actual != self.expected {
            return Err(StoreError::HashMismatch {
                expected: self.expected.clone(),
                actual,
            });
        }
        if self.path.is_file() {
            // Someone else uploaded the same content meanwhile.
            return self.store.touch(&self.expected);
        }
        if let Some(file) = self.file.take() {
            // The database will refer to it: it must survive a power cut.
            file.sync_all()?;
        }
        if let Some(parent) = self.path.parent() {
            create_private_dir(parent)?;
        }
        fs::rename(&self.tmp, &self.path)?;
        self.kept = true;
        Ok(())
    }
}

impl Drop for BlobWriter {
    fn drop(&mut self) {
        if !self.kept {
            self.file = None; // Windows cannot delete an open file
            let _ = fs::remove_file(&self.tmp);
            self.store.used.fetch_sub(self.size, Ordering::Relaxed);
        }
    }
}

/// The paths inside a directory.
fn entries(dir: &Path) -> Result<Vec<PathBuf>, StoreError> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    Ok(fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<_, _>>()?)
}

fn missing(e: io::Error, hash: &str) -> StoreError {
    if e.kind() == io::ErrorKind::NotFound {
        StoreError::NotFound(hash.to_string())
    } else {
        StoreError::Io(e)
    }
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
            Self::with_limit(u64::MAX)
        }
        fn with_limit(limit: u64) -> Self {
            let root =
                std::env::temp_dir().join(format!("ova-store-test-{}", rand::random::<u64>()));
            let store = BlobStore::with_limit(&root, limit).unwrap();
            Self { store, root }
        }
        fn put(&self, data: &[u8]) -> Hash {
            let h = BlobStore::hash_bytes(data);
            self.store.write(&h, data).unwrap();
            h
        }
        fn leftovers(&self) -> usize {
            fs::read_dir(self.root.join("tmp")).unwrap().count()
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
        let h = t.put(data);
        assert_eq!(t.put(data), h, "storing again is harmless");
        assert!(t.store.exists(&h));
        assert_eq!(t.store.read_all(&h).unwrap(), data);
        assert_eq!(t.store.used(), data.len() as u64, "counted once");
        // Path layout: .../blobs/aa/bb/<hash>.
        let p = t.store.path_for(&h).unwrap();
        assert!(p.ends_with(Path::new("blobs").join(&h[0..2]).join(&h[2..4]).join(&h)));
    }

    #[test]
    fn a_large_blob_arrives_in_pieces() {
        let t = TempStore::new();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        let h = BlobStore::hash_bytes(&data);
        let mut w = t.store.begin(&h, data.len() as u64).unwrap();
        for piece in data.chunks(7_001) {
            assert!(!t.store.exists(&h), "invisible until complete");
            w.write(piece).unwrap();
        }
        w.finish().unwrap();
        assert_eq!(t.store.read_all(&h).unwrap(), data);
        assert_eq!(t.leftovers(), 0);
    }

    #[test]
    fn content_that_is_not_what_was_announced_leaves_no_trace() {
        let t = TempStore::new();
        let h = BlobStore::hash_bytes(b"something else");
        let err = t.store.write(&h, b"actual bytes").unwrap_err();
        assert!(matches!(err, StoreError::HashMismatch { .. }), "{err:?}");

        let mut long = t.store.begin(&h, 4).unwrap();
        assert!(matches!(
            long.write(b"12345"),
            Err(StoreError::SizeMismatch { .. })
        ));
        drop(long);
        let mut short = t.store.begin(&h, 4).unwrap();
        short.write(b"123").unwrap();
        assert!(matches!(
            short.finish(),
            Err(StoreError::SizeMismatch { .. })
        ));
        drop(t.store.begin(&h, 4).unwrap()); // interrupted

        assert!(!t.store.exists(&h));
        assert_eq!(t.store.used(), 0);
        assert_eq!(t.leftovers(), 0);
    }

    #[test]
    fn the_limit_covers_uploads_in_progress() {
        let t = TempStore::with_limit(10);
        let first = t.store.begin(&BlobStore::hash_bytes(b"a"), 6).unwrap();
        let second = BlobStore::hash_bytes(b"b");
        assert!(matches!(t.store.begin(&second, 6), Err(StoreError::Full)));
        drop(first);
        assert!(t.store.begin(&second, 10).is_ok());
    }

    #[test]
    fn reopening_counts_what_is_there_and_clears_interrupted_uploads() {
        let t = TempStore::new();
        t.put(b"12345");
        fs::write(t.root.join("tmp").join("reste"), b"x").unwrap();
        let again = BlobStore::open(&t.root).unwrap();
        assert_eq!(again.used(), 5);
        assert_eq!(t.leftovers(), 0);
    }

    #[test]
    fn invalid_hashes_never_become_paths() {
        let t = TempStore::new();
        for bad in [
            "nothex",
            "",
            "../../../../etc/passwd",
            &"A".repeat(64),
            &"g".repeat(64),
            &"é".repeat(32),
        ] {
            assert!(
                matches!(t.store.path_for(bad), Err(StoreError::InvalidHash(_))),
                "{bad}"
            );
            assert!(!t.store.exists(bad));
        }
        let absent = BlobStore::hash_bytes(b"never stored");
        assert!(matches!(
            t.store.read_all(&absent),
            Err(StoreError::NotFound(_))
        ));
    }

    #[test]
    fn possession_proof_needs_the_content() {
        let t = TempStore::new();
        // A blob large enough for a meaningful window.
        let data: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let h = t.put(&data);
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
        // Tiny and empty blobs are challenged on all they have.
        for tiny in [&b"abc"[..], b""] {
            let h = t.put(tiny);
            let ch = t.store.issue_challenge(&h).unwrap();
            assert_eq!((ch.offset, ch.len), (0, tiny.len() as u64));
            assert!(t.store.verify_possession(&h, ch, tiny));
        }
    }

    #[test]
    fn sweep_spares_what_is_referenced_or_recent() {
        let t = TempStore::new();
        let kept = t.put(b"keep me");
        let orphan = t.put(b"collect me");
        let live = HashSet::from([kept.clone()]);
        let hour = Duration::from_secs(3600);
        assert_eq!(t.store.sweep(&live, hour).unwrap(), 0, "still fresh");

        // Two hours later…
        let old = SystemTime::now() - 2 * hour;
        for h in [&kept, &orphan] {
            let f = File::options()
                .append(true)
                .open(t.store.path_for(h).unwrap())
                .unwrap();
            f.set_modified(old).unwrap();
        }
        t.store.touch(&orphan).unwrap();
        assert_eq!(t.store.sweep(&live, hour).unwrap(), 0, "about to be used");
        assert_eq!(t.store.sweep(&live, Duration::ZERO).unwrap(), 1);
        assert!(t.store.exists(&kept) && !t.store.exists(&orphan));
        assert_eq!(t.store.used(), 7);
    }
}
