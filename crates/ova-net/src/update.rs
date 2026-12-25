//! New versions: found, checked, and put in the place of the program that runs.
//!
//! What is published is a folder of files, one for each kind of computer, and
//! `SHA256SUMS`: their hashes, under the version they make up. That list is signed,
//! and only the keys written in this program are trusted: wherever the files come
//! from, what gets to run was signed by those who make Ova. Nothing older than what
//! runs is ever offered.
//!
//! Everything here blocks: call it from a thread that may.

use std::env::consts::EXE_SUFFIX;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aws_lc_rs::digest;
use minisign_verify::{PublicKey, Signature};
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use ureq::Agent;

/// Where versions are published, unless `OVA_UPDATE_URL` says otherwise: when this
/// program is built, or when it runs. An address, or a folder.
pub const PUBLISHED_AT: &str = match option_env!("OVA_UPDATE_URL") {
    Some(place) => place,
    None => "https://github.com/OPSCLXN/ova/releases/latest/download",
};

/// Who may sign new versions. Several while one key takes over from another.
const KEYS: &[&str] = &[include_str!("../../../dist/ova.pub")];

/// The list of what is published, and its signature.
pub const SUMS: &str = "SHA256SUMS";
/// The signature of [`SUMS`], as minisign makes it.
pub const SIGNATURE: &str = "SHA256SUMS.minisig";

/// The longest list worth reading, in bytes.
const LONGEST_LIST: u64 = 64 * 1024;
/// The largest program worth receiving, in bytes.
const LARGEST_PROGRAM: u64 = 256 * 1024 * 1024;
/// How long a new program may take to say its version.
const TRIAL: Duration = Duration::from_secs(20);
/// Told apart from the others of this program.
static ATTEMPT: AtomicU32 = AtomicU32::new(0);

/// Why there is no update. In French: it is shown as it is.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// The place where versions are published does not answer.
    #[error("les nouvelles versions sont injoignables : {0}")]
    Unreachable(String),
    /// Nothing is published there.
    #[error("aucune version n'est publiée ici : {0}")]
    Nothing(String),
    /// The signature is not one of ours.
    #[error("la version publiée n'est pas signée par les auteurs d'Ova : elle est refusée")]
    NotOurs,
    /// Signed, but not understood: a later version may know how.
    #[error("la liste des fichiers publiés est incompréhensible")]
    Unreadable,
    /// Nothing is published for this kind of computer.
    #[error("cette version n'est pas publiée pour ce type d'ordinateur")]
    OtherMachine,
    /// What was received is not what was signed.
    #[error("le fichier reçu est abîmé, ou une nouvelle version vient de paraître : réessayez")]
    Damaged,
    /// The new program does not work here.
    #[error("la nouvelle version ne démarre pas sur cet ordinateur ({0}) : rien n'a changé")]
    DoesNotStart(String),
    /// The program cannot be replaced.
    #[error("impossible d'écrire dans {} : {}", .0.display(), plain(.1))]
    Place(PathBuf, io::Error),
    /// Whoever asked for it gave up.
    #[error("mise à jour abandonnée")]
    Abandoned,
}

fn plain(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
            "il faut les droits d'administration".into()
        }
        io::ErrorKind::StorageFull => "il n'y a plus de place sur le disque".into(),
        io::ErrorKind::ConnectionRefused => "personne ne répond à cette adresse".into(),
        io::ErrorKind::NetworkUnreachable
        | io::ErrorKind::HostUnreachable
        | io::ErrorKind::NetworkDown => "pas de réseau".into(),
        io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::UnexpectedEof => "la connexion a été coupée".into(),
        _ => e.to_string(),
    }
}

/// A version of Ova.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// The one of this program.
    ///
    /// # Panics
    /// Never: all programs of the workspace share one version, which has three numbers.
    #[must_use]
    pub fn current() -> Self {
        let text = env!("CARGO_PKG_VERSION");
        text.parse().expect("three numbers")
    }
}

impl FromStr for Version {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let mut parts = text.split('.').map(|part| {
            let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| part.parse().ok()).flatten().ok_or(())
        });
        let mut next = || parts.next().ok_or(())?;
        let version = Self(next()?, next()?, next()?);
        parts.next().is_none().then_some(version).ok_or(())
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// A version that was published, and signed.
#[derive(Clone, Debug)]
pub struct Release {
    /// Its number.
    pub version: Version,
    files: Vec<(String, [u8; 32])>,
}

impl Release {
    /// The list, as `sha256sum -c` understands it. Its first line is the version.
    fn parse(text: &str) -> Option<Self> {
        let (title, lines) = text.split_once('\n')?;
        let version = title.strip_prefix("# Ova ")?.trim_end().parse().ok()?;
        let files = lines.lines().filter(|l| !l.is_empty()).map(|line| {
            let (sum, name) = line.split_once("  ")?;
            Some((name.to_string(), from_hex(sum)?))
        });
        Some(Self {
            version,
            files: files.collect::<Option<_>>()?,
        })
    }

    /// The list of these files, ready to be signed.
    #[must_use]
    pub fn list(version: Version, files: &[(String, [u8; 32])]) -> String {
        let mut text = format!("# Ova {version}\n");
        for (name, sum) in files {
            let sum: String = sum.iter().map(|b| format!("{b:02x}")).collect();
            text += &format!("{sum}  {name}\n");
        }
        text
    }

    fn sum(&self, name: &str) -> Option<[u8; 32]> {
        self.files.iter().find(|(n, _)| n == name).map(|f| f.1)
    }

    /// Whether this file is part of it: see [`file_name`].
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.sum(name).is_some()
    }
}

fn from_hex(text: &str) -> Option<[u8; 32]> {
    let digits = text.as_bytes();
    if digits.len() != 64 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut out = [0; 32];
    for (byte, pair) in out.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

/// The file to fetch for `program` (`ova` or `ova-server`) on this kind of computer:
/// one that works the way this one was built.
#[must_use]
pub fn file_name(program: &str) -> String {
    let system = std::env::consts::OS;
    let processor = std::env::consts::ARCH;
    // The one that needs nothing from the system stays so.
    let still = if cfg!(target_env = "musl") {
        "-statique"
    } else {
        ""
    };
    format!("{program}-{system}-{processor}{still}{EXE_SUFFIX}")
}

enum Source {
    Web(Box<Agent>, String),
    Folder(PathBuf),
}

/// Where versions are published, and who signs them.
pub struct Updates {
    source: Source,
    keys: Vec<PublicKey>,
}

impl fmt::Debug for Updates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = match &self.source {
            Source::Web(_, address) => address.clone(),
            Source::Folder(folder) => folder.display().to_string(),
        };
        f.debug_tuple("Updates").field(&place).finish()
    }
}

/// What is told of a download: how much came, of how much if known. Answers whether to
/// go on.
pub type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>) -> bool;

impl Updates {
    /// Those of Ova, where `OVA_UPDATE_URL` says or at the usual place.
    #[must_use]
    pub fn usual() -> Self {
        Self::at(std::env::var("OVA_UPDATE_URL").ok().as_deref())
    }

    /// Those of Ova, at this address or in this folder rather than at the usual place.
    ///
    /// # Panics
    /// Never: the keys are those of this program.
    #[must_use]
    pub fn at(place: Option<&str>) -> Self {
        let place = place.filter(|p| !p.is_empty());
        let keys: Vec<PublicKey> = KEYS
            .iter()
            .map(|key| PublicKey::decode(key).expect("a key"))
            .collect();
        Self::new(place.unwrap_or(PUBLISHED_AT), keys)
    }

    /// Those published at an address, or in a folder, by the owners of these keys.
    #[must_use]
    pub fn new(place: &str, keys: Vec<PublicKey>) -> Self {
        let place = place.trim_end_matches('/');
        let source = if place.contains("://") {
            // An address that begins safely must remain so wherever it leads.
            Source::Web(
                Box::new(agent(place.starts_with("https:"))),
                place.to_string(),
            )
        } else {
            Source::Folder(PathBuf::from(place))
        };
        Self { source, keys }
    }

    /// Something published: how long it is if known, and what there is to read.
    fn open(&self, name: &str) -> Result<(Option<u64>, Box<dyn Read>), UpdateError> {
        let far = |e: String| UpdateError::Unreachable(e);
        match &self.source {
            Source::Web(agent, address) => {
                let place = format!("{address}/{name}");
                let answer = agent.get(&place).call().map_err(|e| match e {
                    ureq::Error::StatusCode(404 | 410) => UpdateError::Nothing(place.clone()),
                    ureq::Error::StatusCode(code) => far(format!("réponse {code}")),
                    ureq::Error::HostNotFound => far("adresse introuvable".into()),
                    ureq::Error::ConnectionFailed => far("personne ne répond".into()),
                    ureq::Error::Timeout(_) => far("pas de réponse".into()),
                    ureq::Error::Rustls(e) => far(format!("connexion refusée, peu sûre ({e})")),
                    ureq::Error::Io(e) => far(plain(&e)),
                    e => far(e.to_string()),
                })?;
                let body = answer.into_body();
                Ok((body.content_length(), Box::new(body.into_reader())))
            }
            Source::Folder(folder) => {
                let path = folder.join(name);
                let file = File::open(&path).map_err(|e| match e.kind() {
                    io::ErrorKind::NotFound => UpdateError::Nothing(path.display().to_string()),
                    _ => far(format!("{} : {}", path.display(), plain(&e))),
                })?;
                Ok((file.metadata().ok().map(|m| m.len()), Box::new(file)))
            }
        }
    }

    fn text(&self, name: &str) -> Result<String, UpdateError> {
        let mut text = String::new();
        let (_, file) = self.open(name)?;
        let read = file.take(LONGEST_LIST + 1).read_to_string(&mut text);
        read.map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData => UpdateError::Unreadable,
            _ => UpdateError::Unreachable(e.to_string()),
        })?;
        if text.len() as u64 > LONGEST_LIST {
            return Err(UpdateError::Unreadable);
        }
        Ok(text)
    }

    /// The last version published.
    ///
    /// # Errors
    /// If it cannot be known, or was not signed by one of the keys.
    pub fn latest(&self) -> Result<Release, UpdateError> {
        self.read(&self.text(SUMS)?, &self.text(SIGNATURE)?)
    }

    /// The version that this list describes, if it was signed by one of the keys.
    ///
    /// # Errors
    /// [`UpdateError::NotOurs`], or [`UpdateError::Unreadable`] although it is signed.
    pub fn read(&self, list: &str, signature: &str) -> Result<Release, UpdateError> {
        let signature = Signature::decode(signature).map_err(|_| UpdateError::NotOurs)?;
        let signed = |key: &PublicKey| key.verify(list.as_bytes(), &signature, false).is_ok();
        if !self.keys.iter().any(signed) {
            return Err(UpdateError::NotOurs);
        }
        Release::parse(list).ok_or(UpdateError::Unreadable)
    }

    /// The last version published, if it is newer than this one.
    ///
    /// # Errors
    /// The same as for [`Self::latest`].
    pub fn newer(&self) -> Result<Option<Release>, UpdateError> {
        let release = self.latest()?;
        Ok((release.version > Version::current()).then_some(release))
    }

    /// Replace `place`, the file of `program`, by its new version: received beside it,
    /// checked, tried, then renamed. Until that last step nothing has changed; after it,
    /// everything has.
    ///
    /// # Errors
    /// See [`UpdateError`]. The program is then still the one it was.
    pub fn install(
        &self,
        release: &Release,
        program: &str,
        place: &Path,
        progress: Progress<'_>,
    ) -> Result<(), UpdateError> {
        let name = file_name(program);
        let sum = release.sum(&name).ok_or(UpdateError::OtherMachine)?;
        // The file itself rather than a link to it.
        let place = &fs::canonicalize(place).map_err(|e| UpdateError::Place(place.into(), e))?;
        let folder = place.parent().unwrap_or(Path::new("."));
        let at = |e| UpdateError::Place(folder.to_path_buf(), e);
        // A name of its own: two updates at once do not get in each other's way, and the
        // last one done wins.
        let begins = format!(".{program}-nouvelle-");
        remove_leftovers(folder, &begins);
        let (number, end) = (ATTEMPT.fetch_add(1, Ordering::Relaxed), EXE_SUFFIX);
        let part = folder.join(format!("{begins}{}-{number}{end}", std::process::id()));
        let file = File::create(&part).map_err(at)?;
        let outcome = self.receive(&name, sum, &file, progress).and_then(|()| {
            let like = fs::metadata(place).map_err(at)?.permissions();
            file.set_permissions(like).map_err(at)?;
            file.sync_all().map_err(at)?;
            // A program open for writing cannot run.
            drop(file);
            try_out(&part, release.version)?;
            put_in_place(&part, place).map_err(at)
        });
        if outcome.is_err() {
            let _ = fs::remove_file(&part);
        }
        outcome
    }

    fn receive(
        &self,
        name: &str,
        sum: [u8; 32],
        mut to: &File,
        progress: Progress<'_>,
    ) -> Result<(), UpdateError> {
        let (length, mut from) = self.open(name)?;
        if length.is_some_and(|l| l > LARGEST_PROGRAM) {
            return Err(UpdateError::Damaged);
        }
        let write = |e| UpdateError::Place(PathBuf::from(name), e);
        to.set_len(0).map_err(write)?;
        let mut hash = digest::Context::new(&digest::SHA256);
        let mut buffer = vec![0; 64 * 1024];
        let mut received = 0;
        loop {
            if !progress(received, length) {
                return Err(UpdateError::Abandoned);
            }
            let n = match from.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(UpdateError::Unreachable(e.to_string())),
            };
            received += n as u64;
            if received > LARGEST_PROGRAM {
                return Err(UpdateError::Damaged);
            }
            hash.update(&buffer[..n]);
            to.write_all(&buffer[..n]).map_err(write)?;
        }
        if hash.finish().as_ref() == sum {
            Ok(())
        } else {
            Err(UpdateError::Damaged)
        }
    }
}

/// Whether whoever runs this program may put another one in the place of this file: only
/// an administrator writes where programs for everyone are.
#[must_use]
pub fn replaceable(place: &Path) -> bool {
    // The file itself rather than a link to it, as for the update itself.
    let Ok(place) = fs::canonicalize(place) else {
        return false;
    };
    let number = ATTEMPT.fetch_add(1, Ordering::Relaxed);
    let trial = place.with_file_name(format!(".ova-essai-{}-{number}", std::process::id()));
    let written = File::create_new(&trial).is_ok();
    if written {
        let _ = fs::remove_file(&trial);
    }
    written
}

/// What updates cut short left there. Those of today may still be under way.
fn remove_leftovers(folder: &Path, begins: &str) {
    const A_DAY: Duration = Duration::from_secs(24 * 3600);
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(begins);
        let age = || entry.metadata().ok()?.modified().ok()?.elapsed().ok();
        if ours && age().is_some_and(|age| age > A_DAY) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Fetches files, trusting whoever this computer trusts.
fn agent(safe: bool) -> Agent {
    let found = rustls_native_certs::load_native_certs();
    let certs: Vec<Certificate<'static>> = found
        .certs
        .iter()
        .map(|c| Certificate::from_der(c).to_owned())
        .collect();
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::new_with_certs(&certs))
        .unversioned_rustls_crypto_provider(Arc::new(crate::tls::cryptography()))
        .build();
    Agent::config_builder()
        .https_only(safe)
        .user_agent("ova")
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .new_agent()
}

/// Whether a program starts here and is of this version: another processor or an older
/// system could make it useless, and it is about to take the place of one that works.
fn try_out(program: &Path, version: Version) -> Result<(), UpdateError> {
    let fails = |why: String| UpdateError::DoesNotStart(why);
    let begun = Instant::now();
    let mut child = loop {
        let mut command = Command::new(program);
        command
            .arg("version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        match command.spawn() {
            Ok(child) => break child,
            // Another thread starting a program holds the file open for an instant.
            Err(e)
                if e.kind() == io::ErrorKind::ExecutableFileBusy
                    && begun.elapsed() < Duration::from_secs(2) =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(fails(e.to_string())),
        }
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if begun.elapsed() < TRIAL => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fails("elle ne répond pas".into()));
            }
            Err(e) => return Err(fails(e.to_string())),
        }
    };
    // One line: it cannot have filled the pipe.
    let say = |from: Option<&mut dyn Read>| {
        let mut text = String::new();
        if let Some(from) = from {
            let _ = from.take(4096).read_to_string(&mut text);
        }
        text.trim().to_string()
    };
    let said = say(child.stdout.as_mut().map(|o| o as &mut dyn Read));
    if status.success() && said.ends_with(&format!(" {version}")) {
        return Ok(());
    }
    let complaint = say(child.stderr.as_mut().map(|e| e as &mut dyn Read));
    let first = complaint.lines().next().unwrap_or_default();
    Err(fails(if first.is_empty() {
        status.to_string()
    } else {
        first.to_string()
    }))
}

/// Rename the new program over the old one.
#[cfg(not(windows))]
fn put_in_place(new: &Path, place: &Path) -> io::Result<()> {
    fs::rename(new, place)?;
    // So that a power cut now does not undo it.
    if let Some(folder) = place.parent() {
        File::open(folder)?.sync_all()?;
    }
    Ok(())
}

/// The same where a program that runs can be renamed but not replaced: the old one goes
/// by another name, until [`clean_up`].
#[cfg(windows)]
fn put_in_place(new: &Path, place: &Path) -> io::Result<()> {
    let aside = (0..100)
        .map(|n| old_name(place, n))
        .find(|old| !old.exists() || fs::remove_file(old).is_ok())
        .ok_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists))?;
    patiently(|| fs::rename(place, &aside))?;
    patiently(|| fs::rename(new, place)).inspect_err(|_| {
        let _ = fs::rename(&aside, place);
    })
}

/// Whatever inspects new files on Windows holds them for a moment.
#[cfg(windows)]
fn patiently(mut work: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let begun = Instant::now();
    loop {
        match work() {
            Err(_) if begun.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            done => return done,
        }
    }
}

/// Where a program goes when another takes its place.
#[cfg(windows)]
fn old_name(place: &Path, n: u32) -> PathBuf {
    let name = place.file_stem().unwrap_or_default().to_string_lossy();
    place.with_file_name(format!("{name}-ancienne-{n}.exe"))
}

/// Remove what an update left behind, as soon as it can be: a program that runs cannot be
/// removed on Windows.
pub fn clean_up() {
    #[cfg(windows)]
    if let Ok(place) = std::env::current_exe() {
        for n in 0..100 {
            let _ = fs::remove_file(old_name(&place, n));
        }
    }
}

/// Update `program`, which runs, from the command line: `say` tells what happens. The
/// version installed, if there was a newer one.
///
/// # Errors
/// See [`UpdateError`].
pub fn by_hand(
    program: &str,
    updates: &Updates,
    say: &mut dyn FnMut(&str),
) -> Result<Option<Version>, UpdateError> {
    let here = std::env::current_exe().map_err(|e| UpdateError::Place(program.into(), e))?;
    let Some(release) = updates.newer()? else {
        return Ok(None);
    };
    say(&format!("Réception d'Ova {}…", release.version));
    let mut last = 0;
    updates.install(&release, program, &here, &mut |received, length| {
        let percent = received * 100 / length.unwrap_or(received).max(1);
        if length.is_some() && percent >= last + 10 {
            last = percent;
            say(&format!("  {percent} %"));
        }
        true
    })?;
    Ok(Some(release.version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use minisign::KeyPair;
    use std::net::TcpListener;

    struct Signer(KeyPair);

    impl Signer {
        fn new() -> Self {
            let pair = KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519);
            Self(pair.unwrap())
        }

        fn key(&self) -> PublicKey {
            PublicKey::from_base64(&self.0.pk.to_base64()).unwrap()
        }

        fn sign(&self, text: &str) -> String {
            let signature = minisign::sign(None, &self.0.sk, text.as_bytes(), None, None);
            signature.unwrap().into_string()
        }
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("ova-maj-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn hash(data: &[u8]) -> [u8; 32] {
        let sum = digest::digest(&digest::SHA256, data);
        sum.as_ref().try_into().unwrap()
    }

    /// Publish these files as a version.
    fn publish(at: &Path, by: &Signer, version: Version, files: &[(String, Vec<u8>)]) {
        for (name, data) in files {
            fs::write(at.join(name), data).unwrap();
        }
        let sums: Vec<_> = files.iter().map(|(n, d)| (n.clone(), hash(d))).collect();
        let list = Release::list(version, &sums);
        fs::write(at.join(SIGNATURE), by.sign(&list)).unwrap();
        fs::write(at.join(SUMS), list).unwrap();
    }

    #[cfg(unix)]
    fn go_on(_: u64, _: Option<u64>) -> bool {
        true
    }

    #[test]
    fn versions_are_compared_by_number() {
        let v = |t: &str| t.parse::<Version>();
        assert_eq!(v("1.10.2"), Ok(Version(1, 10, 2)));
        assert!(v("1.10.0") > v("1.9.9"));
        for bad in [
            "", "1", "1.2", "1.2.3.4", "1.2.x", "+1.2.3", "1.2.-3", "1..3", "v1.2.3",
        ] {
            assert_eq!(v(bad), Err(()), "{bad}");
        }
        assert_eq!(Version(1, 2, 3).to_string(), "1.2.3");
        assert!(Version::current() <= Version(99, 0, 0));
    }

    #[test]
    fn the_keys_of_this_program_can_be_read() {
        assert_eq!(Updates::usual().keys.len(), KEYS.len());
    }

    #[test]
    fn only_what_is_signed_by_a_known_key_counts() {
        let at = folder("signature");
        let (ours, theirs) = (Signer::new(), Signer::new());
        let latest = |keys: &[&Signer]| {
            let keys = keys.iter().map(|k| k.key()).collect();
            Updates::new(at.to_str().unwrap(), keys).latest()
        };
        assert!(matches!(latest(&[&ours]), Err(UpdateError::Nothing(_))));

        publish(&at, &ours, Version(9, 1, 0), &[]);
        assert_eq!(latest(&[&ours]).unwrap().version, Version(9, 1, 0));
        assert!(latest(&[&theirs, &ours]).is_ok(), "one of several keys");
        assert!(matches!(latest(&[&theirs]), Err(UpdateError::NotOurs)));

        // The least change to the list, and it is worth nothing.
        fs::write(at.join(SUMS), "# Ova 9.2.0\n").unwrap();
        assert!(matches!(latest(&[&ours]), Err(UpdateError::NotOurs)));
        fs::write(at.join(SIGNATURE), "n'importe quoi").unwrap();
        assert!(matches!(latest(&[&ours]), Err(UpdateError::NotOurs)));

        // Signed, but in no way we know.
        for odd in [
            "# Autre 9.2.0\n",
            "# Ova 9.2.0\nabc  ova\n",
            "# Ova 9\n",
            "",
        ] {
            fs::write(at.join(SUMS), odd).unwrap();
            fs::write(at.join(SIGNATURE), ours.sign(odd)).unwrap();
            assert!(
                matches!(latest(&[&ours]), Err(UpdateError::Unreadable)),
                "{odd:?}"
            );
        }
        fs::remove_dir_all(at).unwrap();
    }

    #[test]
    fn nothing_older_is_offered() {
        let at = folder("retour");
        let ours = Signer::new();
        let updates = Updates::new(at.to_str().unwrap(), vec![ours.key()]);
        publish(&at, &ours, Version(0, 0, 0), &[]);
        assert!(updates.newer().unwrap().is_none());
        publish(&at, &ours, Version::current(), &[]);
        assert!(updates.newer().unwrap().is_none());
        publish(&at, &ours, Version(999, 0, 0), &[]);
        assert!(updates.newer().unwrap().is_some());
        fs::remove_dir_all(at).unwrap();
    }

    /// Answers requests with the files of a folder, as a web server would.
    #[cfg(unix)]
    fn serve(at: PathBuf) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/v/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() > 0 {
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                let path = request.split(' ').nth(1).unwrap();
                let head = if let Some(name) = path.strip_prefix("/v/") {
                    // Elsewhere first, as GitHub does.
                    format!("302 Found\r\nLocation: /ailleurs/{name}\r\nContent-Length: 0")
                } else if let Ok(data) = fs::read(at.join(path.rsplit('/').next().unwrap())) {
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}", data.len());
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(b"\r\nConnection: close\r\n\r\n");
                    let _ = stream.write_all(&data);
                    continue;
                } else {
                    "404 Not Found\r\nContent-Length: 0".into()
                };
                let answer = format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        address
    }

    /// A program that only says its version.
    #[cfg(unix)]
    fn saying(text: &str) -> Vec<u8> {
        format!("#!/bin/sh\necho \"{text}\"\n").into_bytes()
    }

    #[cfg(unix)]
    #[test]
    fn a_new_version_takes_the_place_of_the_old_one() {
        use std::os::unix::fs::PermissionsExt;
        let (at, home) = (folder("publie"), folder("installe"));
        let ours = Signer::new();
        let place = home.join("ova");
        fs::write(&place, saying("ova 1.0.0")).unwrap();
        fs::set_permissions(&place, fs::Permissions::from_mode(0o755)).unwrap();
        // It is reached through a link, as is common.
        let link = home.join("lien");
        std::os::unix::fs::symlink(&place, &link).unwrap();

        let new = saying("ova 999.0.0");
        let name = file_name("ova");
        publish(
            &at,
            &ours,
            Version(999, 0, 0),
            &[(name.clone(), new.clone())],
        );
        let updates = Updates::new(&serve(at.clone()), vec![ours.key()]);
        let release = updates.newer().unwrap().unwrap();
        let mut seen = Vec::new();
        let mut progress = |received, length| {
            seen.push((received, length));
            true
        };
        updates
            .install(&release, "ova", &link, &mut progress)
            .unwrap();
        let length = new.len() as u64;
        assert_eq!(seen, [(0, Some(length)), (length, Some(length))]);
        assert_eq!(fs::read(&place).unwrap(), new);
        assert!(link.is_symlink());
        let mode = fs::metadata(&place).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(
            fs::read_dir(&home).unwrap().count(),
            2,
            "nothing left behind"
        );

        // Whatever goes wrong changes nothing.
        let expect = |program: &str, go: Progress<'_>, wanted: &str| {
            let e = updates.install(&release, program, &place, go).unwrap_err();
            assert!(e.to_string().contains(wanted), "{e}");
            assert_eq!(fs::read(&place).unwrap(), new);
            assert_eq!(fs::read_dir(&home).unwrap().count(), 2);
        };
        expect("autre", &mut go_on, "pas publiée pour ce type");
        expect("ova", &mut |received, _| received == 0, "abandonnée");
        fs::write(at.join(&name), saying("ova 999.0.0 ?")).unwrap();
        expect("ova", &mut go_on, "abîmé");
        fs::remove_file(at.join(&name)).unwrap();
        expect("ova", &mut go_on, "aucune version");

        // Signed and whole, but it does not run here, or is not what it says.
        for (bad, wanted) in [
            (saying("ova 998.0.0"), "exit status: 0"),
            (
                b"#!/bin/sh\necho trop vieux >&2\nexit 1\n".to_vec(),
                "trop vieux",
            ),
            (b"\x7fELF ailleurs".to_vec(), "ne démarre pas"),
        ] {
            publish(&at, &ours, Version(999, 0, 0), &[(name.clone(), bad)]);
            let release = updates.newer().unwrap().unwrap();
            let e = updates.install(&release, "ova", &place, &mut go_on);
            let e = e.unwrap_err().to_string();
            assert!(e.contains(wanted) && e.contains("rien n'a changé"), "{e}");
            assert_eq!(fs::read(&place).unwrap(), new);
        }
        fs::remove_dir_all(at).unwrap();
        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn two_updates_at_once_do_not_mix() {
        let (at, home) = (folder("deux"), folder("deux-ici"));
        let ours = Signer::new();
        let place = home.join("ova");
        fs::write(&place, "ancien").unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        fs::set_permissions(&place, mode).unwrap();
        // Left by one that was cut short, long ago.
        let left = home.join(".ova-nouvelle-1-0");
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(48 * 3600);
        File::create(&left).unwrap().set_modified(long_ago).unwrap();

        let new = saying("ova 999.0.0");
        let files = [(file_name("ova"), new.clone())];
        publish(&at, &ours, Version(999, 0, 0), &files);
        let updates = Updates::new(at.to_str().unwrap(), vec![ours.key()]);
        let release = updates.latest().unwrap();
        let mut second = None;
        let first = updates.install(&release, "ova", &place, &mut |received, _| {
            if received > 0 {
                second = Some(updates.install(&release, "ova", &place, &mut go_on));
            }
            true
        });
        assert!(
            first.is_ok() && matches!(second, Some(Ok(()))),
            "{second:?}"
        );
        assert_eq!(fs::read(&place).unwrap(), new);
        assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
        fs::remove_dir_all(at).unwrap();
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_program_makes_way_for_another() {
        let home = folder("place");
        let place = home.join("ova.exe");
        for n in 0..3 {
            fs::write(&place, format!("version {n}")).unwrap();
            let new = home.join("nouvelle.exe");
            fs::write(&new, format!("version {}", n + 1)).unwrap();
            put_in_place(&new, &place).unwrap();
            assert_eq!(
                fs::read_to_string(&place).unwrap(),
                format!("version {}", n + 1)
            );
            assert!(!new.exists());
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn nobody_answers() {
        let nobody = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let updates = Updates::new(&format!("http://{nobody}"), Vec::new());
        assert!(matches!(updates.latest(), Err(UpdateError::Unreachable(_))));
        // What begins safely stays so.
        let updates = Updates::new("https://127.0.0.1:1", Vec::new());
        assert!(matches!(updates.latest(), Err(UpdateError::Unreachable(_))));
    }
}
