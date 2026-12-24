//! Sending and receiving files.
//!
//! A file is identified by the hash of its content. One the server already has
//! is not sent again: proving one holds it is enough. One received is checked
//! against its hash before it appears under its name.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use ova_net::DataWriter;
use ova_proto::{Attachment, ClientMsg, MessageId, ServerMsg, Ticket, MAX_INLINE_ATTACHMENT};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use super::{lock, Live, Lost, Remote};

/// Bytes read from disk at a time.
const PIECE: usize = 64 * 1024;

/// A download that receives nothing for this long is abandoned.
const STALLED: Duration = Duration::from_secs(45);

/// How long the server may take to say that it saw an upload stop halfway.
const GIVING_UP: Duration = Duration::from_secs(3);

/// How long the server may take to check and keep a file it has received: its disk
/// may be slow, and the file large.
const CHECKING: Duration = Duration::from_secs(600);

/// Why a transfer failed.
#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    /// The file on this side cannot be read or written.
    #[error("{0}")]
    Local(#[from] std::io::Error),
    /// The server said no.
    #[error("{0}")]
    Refused(String),
    /// It was not wanted any more.
    #[error("envoi abandonné")]
    GivenUp,
    /// The connection was lost.
    #[error(transparent)]
    Lost(#[from] Lost),
    /// What was received is not the announced file.
    #[error("le fichier reçu est endommagé")]
    Corrupted,
}

fn unexpected(msg: ServerMsg) -> TransferError {
    match msg {
        ServerMsg::Error { detail, .. } => TransferError::Refused(detail),
        other => {
            tracing::warn!("réponse inattendue : {}", super::kind(&other));
            TransferError::Refused("réponse inattendue du serveur".into())
        }
    }
}

/// Run file work on a thread that may block.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)))
}

/// Contents on their way to the server. Each travels once at a time: whoever has
/// the same to send waits, and then only has to say so.
pub(super) type Sending = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

/// One's place among those who send the same content, given back at the end.
struct Turn<'a> {
    sending: &'a Sending,
    hash: String,
    turn: Arc<tokio::sync::Mutex<()>>,
}

impl<'a> Turn<'a> {
    fn new(sending: &'a Sending, hash: &str) -> Self {
        let turn = lock(sending).entry(hash.into()).or_default().clone();
        Self {
            sending,
            hash: hash.into(),
            turn,
        }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut all = lock(self.sending);
        // The one in the list, and this one: nobody else waits.
        if Arc::strong_count(&self.turn) == 2 {
            all.remove(&self.hash);
        }
    }
}

impl Remote {
    /// Send the file at `path`, telling `go_on` how far it is, as
    /// `(bytes sent, total)`, and stopping there if it says so. Returns what to
    /// attach to a message.
    ///
    /// # Errors
    /// See [`TransferError`].
    pub async fn upload(
        &self,
        path: &Path,
        go_on: impl Fn(u64, u64) -> bool,
    ) -> Result<Attachment, TransferError> {
        let from = path.to_path_buf();
        let (hash, size) = blocking(move || hash_file(&from)).await?;
        let turn = Turn::new(&self.shared.sending, &hash);
        let _held = turn.turn.lock().await;
        let offer = ClientMsg::AttachOffer {
            hash: hash.clone(),
            size,
        };
        match self.request(offer).await? {
            ServerMsg::AttachReady { .. } => {}
            ServerMsg::AttachChallenge { offset, len, .. } => {
                let from = path.to_path_buf();
                let window = blocking(move || read_window(&from, offset, len)).await?;
                let proof = ClientMsg::AttachProof {
                    hash: hash.clone(),
                    window,
                };
                match self.request(proof).await? {
                    ServerMsg::AttachReady { .. } => {}
                    other => return Err(unexpected(other)),
                }
            }
            ServerMsg::AttachNeedUpload { ticket, .. } => {
                if size <= MAX_INLINE_ATTACHMENT as u64 {
                    self.upload_inline(path, &hash).await?;
                } else {
                    self.upload_stream(path, &hash, size, ticket, &go_on)
                        .await?;
                }
            }
            other => return Err(unexpected(other)),
        }
        go_on(size, size);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        Ok(Attachment {
            hash,
            name: name.into_owned(),
            mime: mime_of(path).to_string(),
            size,
        })
    }

    async fn upload_inline(&self, path: &Path, hash: &str) -> Result<(), TransferError> {
        let from = path.to_path_buf();
        let bytes = blocking(move || std::fs::read(from)).await?;
        let msg = ClientMsg::AttachUpload {
            hash: hash.to_string(),
            bytes,
        };
        match self.request(msg).await? {
            ServerMsg::AttachReady { .. } => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    async fn upload_stream(
        &self,
        path: &Path,
        hash: &str,
        size: u64,
        ticket: Ticket,
        go_on: &impl Fn(u64, u64) -> bool,
    ) -> Result<(), TransferError> {
        let (tx, verdict) = oneshot::channel();
        let conn = {
            let live = self.live().ok_or(Lost)?;
            lock(&live.uploads).insert(hash.to_string(), tx);
            live.conn.clone()
        };
        let stream = conn.open_data(ticket).await.map_err(|_| Lost)?;
        let sent = send_file(stream, path.to_path_buf(), size, go_on).await;
        if !matches!(sent, Ok(true)) {
            // The server says that it failed, unless it stopped before its
            // beginning was read. Until then the same content must not be sent
            // again: that answer would pass for its own.
            let _ = timeout(GIVING_UP, verdict).await;
            if let Some(live) = self.live() {
                lock(&live.uploads).remove(hash);
            }
            return Err(sent.err().map_or(TransferError::GivenUp, Into::into));
        }
        // The server checks the content before accepting it.
        match timeout(CHECKING, verdict).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(detail))) => Err(TransferError::Refused(detail)),
            _ => Err(Lost.into()),
        }
    }

    /// Receive an attachment of `message` into the new file `dest`, reporting
    /// `(bytes received, total)` as it goes.
    ///
    /// # Errors
    /// See [`TransferError`]. Nothing is left at `dest` on failure.
    pub async fn download(
        &self,
        message: MessageId,
        hash: &str,
        dest: &Path,
        progress: impl Fn(u64, u64),
    ) -> Result<(), TransferError> {
        let fetch = ClientMsg::AttachFetch {
            message,
            hash: hash.to_string(),
        };
        let (size, ticket) = match self.request(fetch).await? {
            ServerMsg::AttachStream { size, ticket, .. } => (size, ticket),
            other => return Err(unexpected(other)),
        };
        let live = self.live().ok_or(Lost)?;
        let mut data = claim(&live, ticket).await?;
        drop(live);

        let (tx, rx) = mpsc::channel::<Bytes>(8);
        let (to, expected) = (dest.to_path_buf(), hash.to_string());
        let writing = tokio::task::spawn_blocking(move || write_file(&to, &expected, size, rx));
        let mut received = 0;
        while let Ok(Ok(Some(piece))) = timeout(STALLED, data.read()).await {
            received += piece.len() as u64;
            if tx.send(piece).await.is_err() {
                break; // the disk refused: its error follows
            }
            progress(received, size);
        }
        drop(tx);
        match writing.await {
            Ok(Err(TransferError::Corrupted)) if received < size => Err(Lost.into()),
            Ok(done) => done,
            Err(e) => Err(std::io::Error::other(e).into()),
        }
    }
}

/// The stream announced by `ticket`, whether or not it is already there.
async fn claim(live: &Arc<Live>, ticket: Ticket) -> Result<ova_net::DataReader, TransferError> {
    let rx = {
        let mut downloads = lock(&live.downloads);
        if let Some(data) = downloads.early.remove(&ticket) {
            return Ok(data);
        }
        let (tx, rx) = oneshot::channel();
        downloads.expected.insert(ticket, tx);
        rx
    };
    match timeout(STALLED, rx).await {
        Ok(Ok(data)) => Ok(data),
        _ => Err(Lost.into()),
    }
}

/// Returns whether it went to the end, as far as this side can tell.
async fn send_file(
    mut stream: DataWriter,
    path: PathBuf,
    size: u64,
    go_on: &impl Fn(u64, u64) -> bool,
) -> std::io::Result<bool> {
    let (tx, mut pieces) = mpsc::channel::<std::io::Result<Bytes>>(4);
    tokio::task::spawn_blocking(move || {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(e) => {
                let _ = tx.blocking_send(Err(e));
                return;
            }
        };
        loop {
            let mut piece = vec![0; PIECE];
            let read = file.read(&mut piece).map(|n| {
                piece.truncate(n);
                Bytes::from(piece)
            });
            let last = !matches!(&read, Ok(p) if !p.is_empty());
            if last && read.is_ok() || tx.blocking_send(read).is_err() || last {
                return;
            }
        }
    });
    let mut sent = 0;
    while let Some(piece) = pieces.recv().await {
        let piece = match piece {
            Ok(piece) => piece,
            Err(e) => {
                stream.abort();
                return Err(e);
            }
        };
        sent += piece.len() as u64;
        if stream.write(piece).await.is_err() {
            // The server lost interest; its verdict says why.
            return Ok(true);
        }
        if !go_on(sent.min(size), size) {
            stream.abort();
            return Ok(false);
        }
    }
    let _ = stream.finish().await;
    Ok(true)
}

fn hash_file(path: &Path) -> std::io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("ce n'est pas un fichier"));
    }
    let mut hasher = blake3::Hasher::new();
    let mut size = 0;
    let mut piece = vec![0; PIECE];
    loop {
        match file.read(&mut piece)? {
            0 => break,
            n => {
                hasher.update(&piece[..n]);
                size += n as u64;
            }
        }
    }
    Ok((hasher.finalize().to_hex().to_string(), size))
}

fn read_window(path: &Path, offset: u64, len: u64) -> std::io::Result<Vec<u8>> {
    // What a server may ask for is small; do not let one ask for more.
    if len > PIECE as u64 {
        return Err(std::io::Error::other("demande excessive du serveur"));
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut window = vec![0; len as usize];
    file.read_exact(&mut window)?;
    Ok(window)
}

/// Write what comes through `pieces` next to `dest`, and give it its name once
/// it proves to be the expected content.
fn write_file(
    dest: &Path,
    expected: &str,
    size: u64,
    mut pieces: mpsc::Receiver<Bytes>,
) -> Result<(), TransferError> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // The same file may be received twice at once: each writes its own.
    let mut partial = dest.as_os_str().to_owned();
    partial.push(format!(".{:08x}.partiel", rand::random::<u32>()));
    let partial = PathBuf::from(partial);
    let written = (|| {
        let mut file = File::create_new(&partial)?;
        let mut hasher = blake3::Hasher::new();
        let mut received = 0;
        while let Some(piece) = pieces.blocking_recv() {
            received += piece.len() as u64;
            if received > size {
                return Err(TransferError::Corrupted);
            }
            hasher.update(&piece);
            file.write_all(&piece)?;
        }
        if hasher.finalize().to_hex().as_str() != expected {
            return Err(TransferError::Corrupted);
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&partial, dest)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

/// A name that is only a name, on any system: no folders, no signs Windows gives
/// a meaning to, none of its devices. The server cleans names too, but a client
/// trusts no one with its disk.
fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean = |c: char| match c {
        '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
        c if c.is_control() => '_',
        c => c,
    };
    let name: String = last.chars().map(clean).collect();
    let name = name.trim_end_matches(['.', ' ']).trim_start();
    if name.is_empty() {
        return "fichier".into();
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let numbered = |device: &str| {
        let number = stem
            .get(..3)
            .filter(|s| s.eq_ignore_ascii_case(device))
            .and_then(|_| stem.get(3..));
        number.is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    let device = ["con", "prn", "aux", "nul"]
        .iter()
        .any(|d| stem.eq_ignore_ascii_case(d));
    if device || numbered("com") || numbered("lpt") {
        return format!("_{name}");
    }
    name.into()
}

/// A path in `dir` for a file called `name` that does not exist yet: `photo.png`,
/// then `photo (2).png`, and so on.
#[must_use]
pub fn free_path(dir: &Path, name: &str) -> PathBuf {
    let name = safe_name(name);
    let first = dir.join(&name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (name.clone(), String::new()),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// The type of a file, going by its extension.
#[must_use]
pub fn mime_of(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "ogv" => "video/ogg",
        "3gp" => "video/3gpp",
        "mpg" | "mpeg" => "video/mpeg",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" | "m4b" => "audio/mp4",
        "aac" => "audio/aac",
        "mka" => "audio/x-matroska",
        "aif" | "aiff" => "audio/aiff",
        "caf" => "audio/x-caf",
        "wma" => "audio/x-ms-wma",
        "amr" => "audio/amr",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_files_never_replace_others_nor_leave_the_folder() {
        let dir = std::env::temp_dir().join(format!("ova-free-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_path(&dir, "a.png"), dir.join("a.png"));
        std::fs::write(dir.join("a.png"), b"").unwrap();
        std::fs::write(dir.join("a (2).png"), b"").unwrap();
        assert_eq!(free_path(&dir, "a.png"), dir.join("a (3).png"));
        assert_eq!(free_path(&dir, "../../x"), dir.join("x"));
        assert_eq!(free_path(&dir, ".."), dir.join("fichier"));
        std::fs::remove_dir_all(&dir).unwrap();
        for (name, safe) in [
            ("C:\\Windows\\notepad.exe", "notepad.exe"),
            ("photo.png:caché", "photo.png_caché"),
            ("quoi ? <non>.txt", "quoi _ _non_.txt"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("Com1.log", "_Com1.log"),
            ("comme.log", "comme.log"),
            ("fin. . ", "fin"),
            ("a\u{7}b", "a_b"),
            ("", "fichier"),
        ] {
            assert_eq!(safe_name(name), safe, "{name:?}");
        }
    }

    #[test]
    fn types_go_by_extension() {
        assert_eq!(mime_of(Path::new("A/Photo.JPG")), "image/jpeg");
        assert_eq!(
            mime_of(Path::new("sans-extension")),
            "application/octet-stream"
        );
    }
}
