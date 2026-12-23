//! Client configuration: the human-editable TOML file that points the client
//! at a server, picks a theme, and overrides keybindings.
//!
//! The file format is **rented** (`toml` + `serde`, §0); the meaning and
//! validation are ours. [`Config::load`] parses and validates; [`Config::save`]
//! writes it back; [`Config::default`] is a ready-to-edit starting point. The
//! resolved [`Keymap`] and theme name are produced here so the rest of the
//! client consumes already-checked values.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::keymap::Keymap;

/// Error loading or validating configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read or written.
    #[error("config io: {0}")]
    Io(#[from] std::io::Error),
    /// The TOML did not parse.
    #[error("config parse: {0}")]
    Parse(#[from] toml::de::Error),
    /// The TOML could not be serialized.
    #[error("config encode: {0}")]
    Encode(#[from] toml::ser::Error),
    /// A value is present but invalid.
    #[error("config invalid: {0}")]
    Invalid(String),
}

/// How to reach the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    /// `host:port` the client dials.
    pub address: String,
    /// The TLS server name offered (the pin is what's enforced).
    pub server_name: String,
    /// The pinned server-certificate DER, hex-encoded. `None` until first
    /// trust-on-first-use or provisioning.
    #[serde(default)]
    pub cert_pin_hex: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            address: "82.66.160.4:25565".into(),
            server_name: "localhost".into(),
            cert_pin_hex: None,
        }
    }
}

/// The whole client configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Server connection.
    pub server: ServerConfig,
    /// Theme name (see [`ova_ui::THEME_NAMES`]).
    pub theme: String,
    /// Keybinding overrides: `action-name` → `chord`. Empty means defaults.
    pub keys: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            theme: "dark".into(),
            keys: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Parse and validate configuration from a TOML string.
    ///
    /// # Errors
    /// [`ConfigError`] on a parse error or an invalid value.
    pub fn from_toml(s: &str) -> Result<Self, ConfigError> {
        let cfg: Config = toml::from_str(s)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Load and validate configuration from a file.
    ///
    /// # Errors
    /// [`ConfigError`] on an I/O, parse, or validation failure.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        Self::from_toml(&std::fs::read_to_string(path)?)
    }

    /// Serialize to a TOML string.
    ///
    /// # Errors
    /// [`ConfigError::Encode`] if serialization fails.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Write the configuration to a file.
    ///
    /// # Errors
    /// [`ConfigError`] on a serialization or I/O failure.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        std::fs::write(path, self.to_toml()?)?;
        Ok(())
    }

    /// Check every value is usable, so the rest of the client needn't.
    ///
    /// # Errors
    /// [`ConfigError::Invalid`] naming the first problem found.
    pub fn validate(&self) -> Result<(), ConfigError> {
        // Address must parse to a socket address.
        self.server
            .address
            .parse::<std::net::SocketAddr>()
            .map_err(|_| ConfigError::Invalid(format!("bad address `{}`", self.server.address)))?;
        if self.server.server_name.trim().is_empty() {
            return Err(ConfigError::Invalid("server_name is empty".into()));
        }
        if let Some(hex) = &self.server.cert_pin_hex {
            if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ConfigError::Invalid("cert_pin_hex is not valid hex".into()));
            }
        }
        if ova_ui::Theme::by_name(&self.theme).is_none() {
            return Err(ConfigError::Invalid(format!(
                "unknown theme `{}` (choices: {})",
                self.theme,
                ova_ui::THEME_NAMES.join(", ")
            )));
        }
        // Key overrides must resolve: build the keymap, which checks them.
        self.keymap()?;
        Ok(())
    }

    /// The pinned certificate bytes, decoded from hex.
    #[must_use]
    pub fn cert_pin(&self) -> Option<Vec<u8>> {
        let hex = self.server.cert_pin_hex.as_ref()?;
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<_, _>>()
            .ok()?;
        Some(bytes)
    }

    /// The resolved theme palette.
    #[must_use]
    pub fn theme(&self) -> ova_ui::Theme {
        ova_ui::Theme::by_name(&self.theme).unwrap_or_default()
    }

    /// The default keymap with this config's overrides applied.
    ///
    /// # Errors
    /// [`ConfigError::Invalid`] if an override names an unknown action or an
    /// unparseable chord.
    pub fn keymap(&self) -> Result<Keymap, ConfigError> {
        let mut km = Keymap::default();
        km.apply_overrides(self.keys.iter().map(|(a, k)| (a.as_str(), k.as_str())))
            .map_err(ConfigError::Invalid)?;
        Ok(km)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{Action, Key, KeyCode};

    #[test]
    fn default_round_trips_through_toml() {
        let cfg = Config::default();
        let s = cfg.to_toml().unwrap();
        let back = Config::from_toml(&s).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn parses_a_realistic_file() {
        let cfg = Config::from_toml(
            r#"
            theme = "light"

            [server]
            address = "10.0.0.5:4433"
            server_name = "ova.example"
            cert_pin_hex = "aabbccdd"

            [keys]
            quit = "ctrl+x"
            send = "alt+enter"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.server.address, "10.0.0.5:4433");
        assert_eq!(cfg.cert_pin(), Some(vec![0xaa, 0xbb, 0xcc, 0xdd]));
        assert_eq!(cfg.theme(), ova_ui::Theme::light());
        let km = cfg.keymap().unwrap();
        assert_eq!(km.action(Key::char('x').ctrl()), Some(Action::Quit));
        assert_eq!(
            km.action(Key {
                ctrl: false,
                alt: true,
                shift: false,
                code: KeyCode::Enter
            }),
            Some(Action::Send)
        );
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::from_toml(
            r#"theme="dark"
            [server]
            address="not-an-address"
            server_name="x""#
        )
        .is_err());
        assert!(Config::from_toml(
            r#"theme="chartreuse"
            [server]
            address="127.0.0.1:1"
            server_name="x""#
        )
        .is_err());
        assert!(Config::from_toml(
            r#"theme="dark"
            [server]
            address="127.0.0.1:1"
            server_name="x"
            cert_pin_hex="xyz""#
        )
        .is_err());
        assert!(Config::from_toml(
            r#"theme="dark"
            [server]
            address="127.0.0.1:1"
            server_name="x"
            [keys]
            fly="ctrl+f""#
        )
        .is_err());
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        // Only a theme given; server + keys default in.
        let cfg = Config::from_toml(r#"theme = "high-contrast""#).unwrap();
        assert_eq!(cfg.server, ServerConfig::default());
        assert_eq!(cfg.theme(), ova_ui::Theme::high_contrast());
    }
}
