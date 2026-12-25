//! What is kept on disk, in two files.
//!
//! - [`Config`], `config.toml`, belongs to the user: they may edit it, and what
//!   the program changes in it leaves their comments alone;
//! - [`State`], `etat.toml`, belongs to the program: the servers known, how to
//!   recognise them, and the open sessions. It is readable by the user only.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use ova_net::update::Version;
use ova_net::{Fingerprint, ServerAddr};
use ova_proto::{MessageTarget, Secret, UserId};
use ova_term::ImageTier;
use serde::{Deserialize, Serialize};

use crate::keymap::Keymap;

/// The server offered when none is known yet.
pub const DEFAULT_SERVER: &str = "82.66.160.4:24454";

/// Why a file cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// It cannot be read or written.
    #[error("{} : {}", .0.display(), .1)]
    Io(PathBuf, std::io::Error),
    /// It says something that makes no sense.
    #[error("{} : {}", .0.display(), .1)]
    Invalid(PathBuf, String),
}

/// How the user is told that something happened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Notifications {
    /// By the desktop and the terminal's bell.
    #[default]
    #[serde(alias = "desktop")]
    Bureau,
    /// By the terminal's bell.
    #[serde(alias = "bell")]
    Cloche,
    /// Only on the screen.
    #[serde(alias = "none")]
    Aucune,
}

/// Sound settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Audio {
    /// The microphone's name; empty for the system's choice.
    pub input: String,
    /// The speakers' name; empty for the system's choice.
    pub output: String,
    /// Loudness of others, in percent.
    pub volume: u16,
    /// Loudness of the microphone, in percent.
    pub gain: u16,
    /// Whether to send nothing while the user is silent.
    pub gate: bool,
    /// Whether to take what the speakers play out of what the microphone hears.
    pub echo: bool,
    /// Whether to take the noises around out of the voice.
    pub noise: bool,
    /// Whether to keep the voice equally loud, near or far.
    pub level: bool,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            volume: 100,
            gain: 100,
            gate: true,
            echo: true,
            noise: true,
            level: true,
        }
    }
}

/// How good the user's camera and screen look to the others, and what it takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    /// For slow connections.
    Econome,
    /// For most.
    #[default]
    Normale,
    /// For fast ones.
    Haute,
}

/// Camera and screen settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Video {
    /// The camera's name; empty for the usual one.
    pub camera: String,
    /// How good what the user shows looks.
    pub quality: Quality,
    /// Whether users see themselves as in a mirror. Others never do.
    pub mirror: bool,
}

impl Default for Video {
    fn default() -> Self {
        Self {
            camera: String::new(),
            quality: Quality::default(),
            mirror: true,
        }
    }
}

/// The user's preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The server offered at first: an address or an `ova://` link.
    pub server: String,
    /// Theme name (see [`ova_ui::THEME_NAMES`]).
    pub theme: String,
    /// How to show pictures: `auto`, or a means the terminal has.
    pub images: String,
    /// Whether to show received pictures without being asked.
    pub previews: bool,
    /// How to tell that something happened.
    pub notifications: Notifications,
    /// Whether notifications say what was written.
    pub notification_text: bool,
    /// Where received files go; empty for the usual folder.
    pub downloads: String,
    /// Whether to look for new versions of Ova, once a day.
    pub updates: bool,
    /// Sound.
    pub audio: Audio,
    /// Camera.
    pub video: Video,
    /// Keys, by action name.
    pub keys: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: DEFAULT_SERVER.into(),
            theme: "sombre".into(),
            images: "auto".into(),
            previews: true,
            notifications: Notifications::default(),
            notification_text: true,
            downloads: String::new(),
            updates: true,
            audio: Audio::default(),
            video: Video::default(),
            keys: BTreeMap::new(),
        }
    }
}

/// The names of the ways to show pictures, best last.
pub const IMAGE_MODES: &[(&str, Option<ImageTier>)] = &[
    ("auto", None),
    ("aucune", Some(ImageTier::None)),
    ("blocs", Some(ImageTier::HalfBlock)),
    ("sixel", Some(ImageTier::Sixel)),
    ("iterm2", Some(ImageTier::Iterm2)),
    ("kitty", Some(ImageTier::Kitty)),
];

impl Config {
    fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        ServerAddr::from_str(&config.server).map_err(|e| format!("server : {e}"))?;
        if ova_ui::Theme::by_name(&config.theme).is_none() {
            return Err(format!(
                "theme : {:?} n'existe pas (choix : {})",
                config.theme,
                ova_ui::THEME_NAMES.join(", ")
            ));
        }
        if !IMAGE_MODES.iter().any(|(n, _)| *n == config.images) {
            let names: Vec<&str> = IMAGE_MODES.iter().map(|(n, _)| *n).collect();
            return Err(format!(
                "images : {:?} n'existe pas (choix : {})",
                config.images,
                names.join(", ")
            ));
        }
        config.keymap()?;
        Ok(config)
    }

    /// Read the file; the default preferences if there is none.
    ///
    /// # Errors
    /// See [`ConfigError`].
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|e| ConfigError::Invalid(path.into(), e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError::Io(path.into(), e)),
        }
    }

    /// Write the preferences that differ from what the file says, leaving the
    /// rest of it — order, comments — as it is.
    ///
    /// # Errors
    /// See [`ConfigError`].
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let invalid = |e: String| ConfigError::Invalid(path.into(), e);
        let before = Self::load(path)?;
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let mut file: toml_edit::DocumentMut = text
            .parse()
            .map_err(|e: toml_edit::TomlError| invalid(e.to_string()))?;
        let table = |c: &Self| toml_edit::ser::to_document(c).map_err(|e| invalid(e.to_string()));
        merge(
            file.as_table_mut(),
            table(&before)?.as_table(),
            table(self)?.as_table(),
        );
        write_private(path, &file.to_string()).map_err(|e| ConfigError::Io(path.into(), e))
    }

    /// The palette chosen.
    #[must_use]
    pub fn palette(&self) -> ova_ui::Theme {
        ova_ui::Theme::by_name(&self.theme).unwrap_or_default()
    }

    /// The way to show pictures chosen, if one is.
    #[must_use]
    pub fn image_tier(&self) -> Option<ImageTier> {
        let mode = IMAGE_MODES.iter().find(|(n, _)| *n == self.images);
        mode.and_then(|(_, tier)| *tier)
    }

    /// The keys chosen.
    ///
    /// # Errors
    /// Says what was not understood.
    pub fn keymap(&self) -> Result<Keymap, String> {
        Keymap::with(self.keys.iter().map(|(a, k)| (a.as_str(), k.as_str())))
            .map_err(|e| format!("keys : {e}"))
    }
}

/// Write to `file` what changed from `before` to `after`.
fn merge(file: &mut toml_edit::Table, before: &toml_edit::Table, after: &toml_edit::Table) {
    for (key, new) in after {
        let old = before.get(key);
        if let (Some(new), Some(old)) = (new.as_table_like(), old.and_then(|o| o.as_table_like())) {
            let same = new.len() == old.len()
                && new.iter().all(|(k, v)| {
                    old.get(k)
                        .is_some_and(|o| o.to_string().trim() == v.to_string().trim())
                });
            if same {
                continue;
            }
            let place = file.entry(key).or_insert_with(toml_edit::table);
            if let Some(place) = place.as_table_like_mut() {
                for (k, v) in new.iter() {
                    let known = old.get(k).map(|o| o.to_string());
                    if known.as_deref().map(str::trim) != Some(v.to_string().trim()) {
                        place.insert(k, v.clone());
                    }
                }
            }
        } else if old.map(|o| o.to_string().trim().to_string())
            != Some(new.to_string().trim().to_string())
        {
            match file.get_mut(key).and_then(|i| i.as_value_mut()) {
                Some(value) => {
                    // Keep what is written after it.
                    let decor = value.decor().clone();
                    if let Some(new) = new.as_value() {
                        *value = new.clone();
                        *value.decor_mut() = decor;
                    }
                }
                None => {
                    file.insert(key, new.clone());
                }
            }
        }
    }
}

/// Write a file only the user can read, all at once: an interrupted write leaves
/// the previous one.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut new = path.as_os_str().to_owned();
    new.push(".nouveau");
    let new = PathBuf::from(new);
    let _ = std::fs::remove_file(&new);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&new)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&new, path)
}

/// A server the user has been to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownServer {
    /// Where it is.
    pub address: ServerAddr,
    /// How to recognise it.
    pub fingerprint: Fingerprint,
    /// What it calls itself.
    pub name: String,
    /// The address last used to log in.
    pub email: String,
    /// The open session, if any.
    pub token: Option<Secret>,
    /// The conversation last open.
    pub last: Option<MessageTarget>,
    /// Servers whose channels are hidden.
    pub collapsed: Vec<u64>,
    /// How loud some people are to be in calls, in percent.
    pub volumes: BTreeMap<UserId, u16>,
}

/// The same, as written in the file.
#[derive(Serialize, Deserialize)]
struct StoredServer {
    address: String,
    fingerprint: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    collapsed: Vec<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    volumes: BTreeMap<String, u16>,
}

fn read_target(text: &str) -> Option<MessageTarget> {
    let (kind, id) = text.split_once(':')?;
    let id = id.parse().ok()?;
    match kind {
        "dm" => Some(MessageTarget::Dm(id)),
        "salon" => Some(MessageTarget::Channel(id)),
        _ => None,
    }
}

#[derive(Default, Serialize, Deserialize)]
struct StoredState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume: Option<u16>,
    #[serde(default)]
    looked: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    newer: Option<String>,
    #[serde(default)]
    server: Vec<StoredServer>,
}

/// What the program remembers from one time to the next.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Known servers, the last used first.
    pub servers: Vec<KnownServer>,
    /// How loud films and sounds are played, in percent, if not as they were recorded.
    pub volume: Option<u16>,
    /// When new versions of Ova were last looked for, in seconds since 1970.
    pub looked: u64,
    /// The one that was newer then.
    pub newer: Option<Version>,
}

impl State {
    fn parse(text: &str) -> Result<Self, String> {
        let stored: StoredState = toml::from_str(text).map_err(|e| e.to_string())?;
        let server = |s: StoredServer| {
            Ok(KnownServer {
                address: s
                    .address
                    .parse()
                    .map_err(|e: ova_net::NetError| e.to_string())?,
                fingerprint: s
                    .fingerprint
                    .parse()
                    .map_err(|e: ova_net::NetError| e.to_string())?,
                name: s.name,
                email: s.email,
                token: s.token.map(Secret::from),
                last: s.last.as_deref().and_then(read_target),
                collapsed: s.collapsed,
                volumes: s
                    .volumes
                    .into_iter()
                    .filter_map(|(user, percent)| Some((user.parse().ok()?, percent)))
                    .collect(),
            })
        };
        let servers: Result<_, String> = stored.server.into_iter().map(server).collect();
        Ok(Self {
            servers: servers?,
            volume: stored.volume,
            looked: stored.looked,
            newer: stored.newer.and_then(|v| v.parse().ok()),
        })
    }

    /// Read the file; nothing is known if there is none.
    ///
    /// # Errors
    /// See [`ConfigError`].
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|e| ConfigError::Invalid(path.into(), e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError::Io(path.into(), e)),
        }
    }

    /// Write the file.
    ///
    /// # Errors
    /// See [`ConfigError`].
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let server = |s: &KnownServer| StoredServer {
            address: address_only(&s.address),
            fingerprint: s.fingerprint.to_hex(),
            name: s.name.clone(),
            email: s.email.clone(),
            token: s.token.as_ref().map(|t| t.expose().to_string()),
            last: s.last.map(|t| match t {
                MessageTarget::Dm(d) => format!("dm:{d}"),
                MessageTarget::Channel(c) => format!("salon:{c}"),
            }),
            collapsed: s.collapsed.clone(),
            volumes: s.volumes.iter().map(|(u, v)| (u.to_string(), *v)).collect(),
        };
        let stored = StoredState {
            volume: self.volume,
            looked: self.looked,
            newer: self.newer.map(|v| v.to_string()),
            server: self.servers.iter().map(server).collect(),
        };
        let text = toml::to_string(&stored)
            .map_err(|e| ConfigError::Invalid(path.into(), e.to_string()))?;
        let text = format!(
            "# Tenu par Ova. Contient vos sessions ouvertes : ne le partagez pas.\n\n{text}"
        );
        write_private(path, &text).map_err(|e| ConfigError::Io(path.into(), e))
    }

    /// The known server at this address.
    #[must_use]
    pub fn find(&self, address: &ServerAddr) -> Option<&KnownServer> {
        self.servers
            .iter()
            .find(|s| same_place(&s.address, address))
    }

    /// Put a server first, as the last used. One already known at this address
    /// keeps what is known of it, unless its identity changed.
    pub fn visit(&mut self, address: &ServerAddr, fingerprint: Fingerprint) -> &mut KnownServer {
        let known = self
            .servers
            .iter()
            .position(|s| same_place(&s.address, address))
            .map(|i| self.servers.remove(i))
            .filter(|s| s.fingerprint == fingerprint);
        let server = known.unwrap_or_else(|| KnownServer {
            address: address.clone(),
            fingerprint,
            name: String::new(),
            email: String::new(),
            token: None,
            last: None,
            collapsed: Vec::new(),
            volumes: BTreeMap::new(),
        });
        self.servers.insert(0, server);
        &mut self.servers[0]
    }
}

/// `host:port`, without the fingerprint a link may carry.
#[must_use]
pub fn address_only(a: &ServerAddr) -> String {
    ServerAddr::new(a.host.clone(), a.port).to_string()
}

fn same_place(a: &ServerAddr, b: &ServerAddr) -> bool {
    a.port == b.port && a.host.eq_ignore_ascii_case(&b.host)
}

/// Where the files are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// The user's preferences.
    pub config: PathBuf,
    /// The program's memory.
    pub state: PathBuf,
    /// Pictures already received, which can be deleted at any time.
    pub cache: PathBuf,
    /// Where received files go, by default.
    pub downloads: PathBuf,
}

impl Paths {
    /// The places this system has for such files. `OVA_HOME` puts them all in
    /// one folder instead, to carry on a key or to try things out.
    #[must_use]
    pub fn usual() -> Self {
        if let Some(home) = std::env::var_os("OVA_HOME").filter(|h| !h.is_empty()) {
            return Self::within(Path::new(&home));
        }
        let or_here = |dir: Option<PathBuf>| dir.unwrap_or_else(|| ".".into());
        Self {
            config: or_here(dirs::config_dir()).join("ova").join("config.toml"),
            state: or_here(dirs::data_local_dir())
                .join("ova")
                .join("etat.toml"),
            cache: or_here(dirs::cache_dir()).join("ova"),
            downloads: or_here(dirs::download_dir().or_else(dirs::home_dir)),
        }
    }

    /// All in one folder.
    #[must_use]
    pub fn within(dir: &Path) -> Self {
        Self {
            config: dir.join("config.toml"),
            state: dir.join("etat.toml"),
            cache: dir.join("cache"),
            downloads: dir.join("recus"),
        }
    }
}

/// A path as people write it: `~` is their folder.
#[must_use]
pub fn expand_home(path: &str) -> PathBuf {
    let rest = path
        .strip_prefix('~')
        .filter(|r| r.is_empty() || r.starts_with(['/', '\\']));
    match (rest, dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches(['/', '\\'])),
        _ => path.into(),
    }
}

/// A path as people read it, with `~` for their folder.
#[must_use]
pub fn short_path(path: &Path) -> String {
    let home = dirs::home_dir();
    match home.as_ref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("ova-config-{}", rand::random::<u64>()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_absent_or_partial_file_is_completed() {
        let dir = Dir::new();
        let path = dir.0.join("config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        std::fs::write(&path, "theme = \"light\"\n[keys]\nquit = \"ctrl+x\"\n").unwrap();
        let c = Config::load(&path).unwrap();
        assert_eq!(c.palette(), ova_ui::Theme::light());
        assert_eq!(c.server, DEFAULT_SERVER);
        assert_eq!(
            c.keymap().unwrap().key_of(crate::keymap::Action::Quit),
            "Ctrl+X"
        );
    }

    #[test]
    fn the_documentation_is_right() {
        let doc = include_str!("../../../docs/CONFIG.md");
        let example = doc.split("```toml\n").nth(1).unwrap();
        let example = example.split("```").next().unwrap();
        let config = Config::parse(example).unwrap();
        let said: toml::Table = example.parse().unwrap();
        // It shows every setting, with its value by default.
        let mut usual = Config::default();
        assert_eq!(said.len(), toml::Table::try_from(&usual).unwrap().len());
        usual.keys.insert("quit".into(), "ctrl+q".into());
        assert_eq!(config, usual);
        for a in crate::keymap::Action::ALL {
            let row = format!("| `{}` | `{}` | {} |", a.name(), a.default_key(), a.label());
            assert!(doc.contains(&row), "{row}");
        }
    }

    #[test]
    fn mistakes_are_explained() {
        for (text, said) in [
            ("theme = \"rose\"", "sombre, clair, contraste"),
            ("images = \"hd\"", "auto, aucune"),
            ("server = \"a:b:c\"", "server"),
            ("them = \"dark\"", "them"),
            ("[keys]\nfly = \"f1\"", "action inconnue : fly"),
            ("[keys]\nquit = \"hyper+q\"", "hyper"),
            ("theme = ", "theme"),
        ] {
            let e = Config::parse(text).unwrap_err();
            assert!(e.contains(said), "{text:?}: {e}");
        }
    }

    #[test]
    fn saving_leaves_the_users_file_as_they_wrote_it() {
        let dir = Dir::new();
        let path = dir.0.join("config.toml");
        let text =
            "# Mes réglages\ntheme = \"clair\" # le jour\n\n[audio]\n# casque\noutput = \"USB\"\n";
        std::fs::write(&path, text).unwrap();
        let mut c = Config::load(&path).unwrap();
        c.save(&path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "nothing changed"
        );
        c.theme = "sombre".into();
        c.audio.volume = 80;
        c.previews = false;
        c.video.camera = "HD".into();
        c.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        for kept in [
            "# Mes réglages",
            "theme = \"sombre\" # le jour",
            "# casque",
            "volume = 80",
        ] {
            assert!(saved.contains(kept), "{kept:?} in\n{saved}");
        }
        assert!(!saved.contains("gain"), "defaults are not written: {saved}");
        assert_eq!(Config::load(&path).unwrap(), c);
        // From nothing at all.
        let path = dir.0.join("neuf").join("config.toml");
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
    }

    #[test]
    fn known_servers_are_remembered_privately() {
        let dir = Dir::new();
        let path = dir.0.join("sous").join("etat.toml");
        let mut s = State::load(&path).unwrap();
        let (a, b) = (ServerAddr::new("a.fr", 1), ServerAddr::new("b.fr", 2));
        let (one, two) = ("11".repeat(32), "22".repeat(32));
        let known = s.visit(&a, one.parse().unwrap());
        known.token = Some("secret".to_string().into());
        known.collapsed = vec![3];
        known.volumes.insert(7, 40);
        known.last = Some(MessageTarget::Channel(9));
        s.visit(&b, two.parse().unwrap());
        s.save(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let mut s = State::load(&path).unwrap();
        assert_eq!(s.servers[0].address, b);
        // Coming back puts it first, with its session…
        let again = ServerAddr::new("A.fr", 1);
        assert_eq!(s.find(&again).unwrap().collapsed, [3]);
        assert_eq!(s.find(&again).unwrap().volumes, BTreeMap::from([(7, 40)]));
        assert_eq!(
            s.find(&again).unwrap().last,
            Some(MessageTarget::Channel(9))
        );
        assert!(s.visit(&again, one.parse().unwrap()).token.is_some());
        assert_eq!(s.servers.len(), 2);
        // … which is not shown to someone else in its place.
        assert!(s.visit(&a, two.parse().unwrap()).token.is_none());
        assert_eq!(s.servers.len(), 2);
    }

    #[test]
    fn paths_are_shortened_and_back() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(expand_home("~/x"), home.join("x"));
        assert_eq!(expand_home("~"), home.join(""));
        assert_eq!(expand_home("~sano/x"), PathBuf::from("~sano/x"));
        assert_eq!(
            short_path(&home.join("x")),
            Path::new("~").join("x").display().to_string()
        );
        assert_eq!(short_path(Path::new("/ailleurs/x")), "/ailleurs/x");
    }
}
