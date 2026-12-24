//! What the operator configures, through environment variables.
//!
//! Everything is optional. A value that makes no sense stops the server at
//! startup with an explanation, rather than being silently replaced; so does a
//! mistyped variable name.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use crate::mail::{SmtpConfig, SmtpSecurity};
use crate::run::Capacity;
use crate::service::Settings;

/// Every variable, with its meaning and default, for `ova-server help`.
pub const VARIABLES: &[(&str, &str)] = &[
    ("OVA_ADDR", "adresse et port d'écoute (0.0.0.0:25565)"),
    (
        "OVA_PUBLIC_HOST",
        "nom ou adresse à mettre dans le lien donné aux utilisateurs",
    ),
    ("OVA_NAME", "nom du serveur, montré aux utilisateurs (Ova)"),
    (
        "OVA_STATE_DIR",
        "dossier des clés, de la base et des fichiers (./ova-state)",
    ),
    ("OVA_DB", "chemin de la base de données (<dossier>/ova.db)"),
    (
        "OVA_OPEN_REGISTRATION",
        "accepter de nouveaux comptes : oui/non (oui)",
    ),
    (
        "OVA_REQUIRE_EMAIL",
        "vérifier les adresses : oui/non (oui si OVA_SMTP_HOST est défini)",
    ),
    (
        "OVA_MAX_ATTACH_MB",
        "taille maximale d'un fichier, en Mo (100)",
    ),
    (
        "OVA_STORAGE_LIMIT_MB",
        "place maximale pour tous les fichiers, en Mo (20480)",
    ),
    (
        "OVA_MAX_STREAM_KBPS",
        "débit maximal d'un participant à un appel, en kbit/s (6000)",
    ),
    (
        "OVA_MAX_CONNECTIONS",
        "connexions simultanées au total (4096)",
    ),
    (
        "OVA_MAX_PER_NETWORK",
        "connexions simultanées depuis une même adresse (64)",
    ),
    (
        "OVA_SMTP_HOST",
        "serveur d'envoi d'e-mails ; sans lui, les codes vont dans le journal",
    ),
    (
        "OVA_SMTP_SECURITY",
        "tls, starttls ou aucune (tls ; starttls si le port est 587)",
    ),
    (
        "OVA_SMTP_PORT",
        "port du serveur d'envoi (465 en tls, 587 en starttls, 25 sinon)",
    ),
    ("OVA_SMTP_USER", "identifiant sur ce serveur"),
    ("OVA_SMTP_PASSWORD", "mot de passe sur ce serveur"),
    (
        "OVA_SMTP_PASSWORD_FILE",
        "ou fichier qui contient ce mot de passe",
    ),
    (
        "OVA_MAIL_FROM",
        "expéditeur, par exemple « Ova <ova@exemple.fr> »",
    ),
];

/// Former names still understood.
const OLD_NAMES: &[(&str, &str)] = &[("OVA_ISSUER", "OVA_NAME")];

/// The server's configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// Where to listen.
    pub addr: SocketAddr,
    /// The host users should connect to, if known.
    pub public_host: Option<String>,
    /// Where keys, database and files live.
    pub state_dir: PathBuf,
    /// The database file.
    pub db: PathBuf,
    /// Room for attachments, in bytes.
    pub storage_limit: u64,
    /// How to send mail, if at all.
    pub smtp: Option<SmtpConfig>,
    /// How many connections to accept.
    pub capacity: Capacity,
    /// The service's settings.
    pub settings: Settings,
}

impl Config {
    /// Read the process's environment.
    ///
    /// # Errors
    /// What is wrong, in French.
    pub fn from_env() -> Result<Self, String> {
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy();
            let known = VARIABLES.iter().any(|(n, _)| *n == name)
                || OLD_NAMES.iter().any(|(n, _)| *n == name);
            if name.starts_with("OVA_") && !known {
                return Err(format!(
                    "la variable {name} n'existe pas (liste : ova-server help)"
                ));
            }
        }
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Read variables through `get`.
    ///
    /// # Errors
    /// What is wrong, in French.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let text = |name: &str| {
            let old = OLD_NAMES.iter().find(|(_, new)| *new == name);
            get(name)
                .or_else(|| old.and_then(|(old, _)| get(old)))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let number = |name: &str, default: u64, max: u64| match text(name) {
            None => Ok(default),
            Some(v) => match v.parse::<u64>() {
                Ok(n) if (1..=max).contains(&n) => Ok(n),
                _ => Err(format!(
                    "{name} doit être un nombre de 1 à {max}, pas {v:?}"
                )),
            },
        };
        let flag = |name: &str, default: bool| match text(name) {
            None => Ok(default),
            Some(v) => match v.to_lowercase().as_str() {
                "1" | "oui" | "true" | "yes" | "on" => Ok(true),
                "0" | "non" | "false" | "no" | "off" => Ok(false),
                _ => Err(format!("{name} doit être oui ou non, pas {v:?}")),
            },
        };

        let addr = text("OVA_ADDR").unwrap_or_else(|| "0.0.0.0:25565".into());
        let addr = addr
            .parse()
            .map_err(|_| format!("OVA_ADDR doit être de la forme 0.0.0.0:25565, pas {addr:?}"))?;
        let state_dir = PathBuf::from(text("OVA_STATE_DIR").unwrap_or_else(|| "ova-state".into()));
        let db = text("OVA_DB").map_or_else(|| state_dir.join("ova.db"), PathBuf::from);
        let smtp = smtp(&text, &number)?;
        let defaults = Settings::default();
        let capacity = Capacity::default();
        let count = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
        Ok(Self {
            addr,
            public_host: text("OVA_PUBLIC_HOST"),
            state_dir,
            db,
            storage_limit: number("OVA_STORAGE_LIMIT_MB", 20_480, 1 << 40)? << 20,
            capacity: Capacity {
                total: count(number(
                    "OVA_MAX_CONNECTIONS",
                    capacity.total as u64,
                    100_000,
                )?),
                per_network: count(number(
                    "OVA_MAX_PER_NETWORK",
                    capacity.per_network as u64,
                    100_000,
                )?),
            },
            settings: Settings {
                name: text("OVA_NAME").unwrap_or(defaults.name),
                require_email: flag("OVA_REQUIRE_EMAIL", smtp.is_some())?,
                open_registration: flag("OVA_OPEN_REGISTRATION", true)?,
                max_attachment_bytes: number("OVA_MAX_ATTACH_MB", 100, 1 << 20)? << 20,
                max_stream_kbps: u32::try_from(number(
                    "OVA_MAX_STREAM_KBPS",
                    u64::from(defaults.max_stream_kbps),
                    1_000_000,
                )?)
                .unwrap_or(defaults.max_stream_kbps),
                session_lifetime: defaults.session_lifetime,
            },
            smtp,
        })
    }
}

fn smtp(
    text: &impl Fn(&str) -> Option<String>,
    number: &impl Fn(&str, u64, u64) -> Result<u64, String>,
) -> Result<Option<SmtpConfig>, String> {
    let Some(host) = text("OVA_SMTP_HOST") else {
        let orphan = ["OVA_SMTP_USER", "OVA_SMTP_PORT", "OVA_MAIL_FROM"]
            .into_iter()
            .find(|n| text(n).is_some());
        return match orphan {
            Some(name) => Err(format!("{name} est défini, mais pas OVA_SMTP_HOST")),
            None => Ok(None),
        };
    };
    let port = number("OVA_SMTP_PORT", 0, 65_535)?;
    let security = match text("OVA_SMTP_SECURITY").map(|s| s.to_lowercase()) {
        None if port == 587 => SmtpSecurity::StartTls,
        None => SmtpSecurity::Tls,
        Some(s) => match s.as_str() {
            "tls" | "ssl" => SmtpSecurity::Tls,
            "starttls" => SmtpSecurity::StartTls,
            "aucune" | "none" => SmtpSecurity::None,
            _ => {
                return Err(format!(
                    "OVA_SMTP_SECURITY doit être tls, starttls ou aucune, pas {s:?}"
                ))
            }
        },
    };
    let local = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if security == SmtpSecurity::None && !local {
        return Err(
            "OVA_SMTP_SECURITY=aucune n'est accepté que pour un serveur sur cette machine : \
             ailleurs, les codes circuleraient en clair"
                .into(),
        );
    }
    let default_port = match security {
        SmtpSecurity::Tls => 465,
        SmtpSecurity::StartTls => 587,
        SmtpSecurity::None => 25,
    };
    let password = match (text("OVA_SMTP_PASSWORD"), text("OVA_SMTP_PASSWORD_FILE")) {
        (Some(p), _) => Some(p),
        (None, Some(path)) => Some(
            std::fs::read_to_string(&path)
                .map_err(|e| format!("OVA_SMTP_PASSWORD_FILE : {path} illisible ({e})"))?
                .trim()
                .to_string(),
        ),
        (None, None) => None,
    };
    let credentials = match (text("OVA_SMTP_USER"), password) {
        (Some(user), Some(password)) => Some((user, password)),
        (None, None) => None,
        (Some(_), None) => return Err("OVA_SMTP_USER est défini, mais pas son mot de passe".into()),
        (None, Some(_)) => {
            return Err("un mot de passe SMTP est défini, mais pas OVA_SMTP_USER".into())
        }
    };
    let from = text("OVA_MAIL_FROM")
        .or_else(|| {
            // Most providers want mail to come from the account that sends it.
            credentials
                .as_ref()
                .map(|(user, _)| user.clone())
                .filter(|u| u.contains('@'))
        })
        .ok_or("OVA_MAIL_FROM est nécessaire pour envoyer des e-mails")?;
    Ok(Some(SmtpConfig {
        host,
        port: if port == 0 {
            default_port
        } else {
            u16::try_from(port).unwrap_or(default_port)
        },
        security,
        credentials,
        from,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(vars: &[(&str, &str)]) -> Result<Config, String> {
        Config::from_lookup(|name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_string())
        })
    }

    #[test]
    fn works_with_nothing_configured() {
        let c = read(&[]).unwrap();
        assert_eq!(c.addr.to_string(), "0.0.0.0:25565");
        assert_eq!(c.db, PathBuf::from("ova-state/ova.db"));
        assert!(c.smtp.is_none() && !c.settings.require_email);
        assert!(c.settings.open_registration);
        // Empty means unset: handy in a file of commented settings.
        assert!(read(&[("OVA_ADDR", " "), ("OVA_SMTP_HOST", "")]).is_ok());
        assert_eq!(
            read(&[("OVA_ISSUER", "Chez moi")]).unwrap().settings.name,
            "Chez moi"
        );
    }

    #[test]
    fn a_typical_mail_setup() {
        let c = read(&[
            ("OVA_SMTP_HOST", "smtp.exemple.fr"),
            ("OVA_SMTP_USER", "ova@exemple.fr"),
            ("OVA_SMTP_PASSWORD", "secret"),
        ])
        .unwrap();
        assert!(c.settings.require_email, "worth requiring once it works");
        let smtp = c.smtp.unwrap();
        assert_eq!((smtp.port, smtp.security), (465, SmtpSecurity::Tls));
        assert_eq!(smtp.from, "ova@exemple.fr");
        assert!(!format!("{smtp:?}").contains("secret"));

        let c = read(&[
            ("OVA_SMTP_HOST", "smtp.exemple.fr"),
            ("OVA_SMTP_PORT", "587"),
            ("OVA_MAIL_FROM", "Ova <a@b.fr>"),
        ]);
        assert_eq!(c.unwrap().smtp.unwrap().security, SmtpSecurity::StartTls);
    }

    #[test]
    fn mistakes_are_explained_not_ignored() {
        let clear = ("OVA_SMTP_SECURITY", "aucune");
        for (vars, about) in [
            (vec![("OVA_ADDR", "25565")], "OVA_ADDR"),
            (vec![("OVA_MAX_ATTACH_MB", "beaucoup")], "OVA_MAX_ATTACH_MB"),
            (vec![("OVA_MAX_ATTACH_MB", "0")], "OVA_MAX_ATTACH_MB"),
            (
                vec![("OVA_REQUIRE_EMAIL", "peut-être")],
                "OVA_REQUIRE_EMAIL",
            ),
            (vec![("OVA_SMTP_USER", "moi")], "OVA_SMTP_HOST"),
            (vec![("OVA_SMTP_HOST", "smtp.exemple.fr")], "OVA_MAIL_FROM"),
            (
                vec![("OVA_SMTP_HOST", "smtp.exemple.fr"), clear],
                "en clair",
            ),
            (
                vec![("OVA_SMTP_HOST", "a.fr"), ("OVA_SMTP_USER", "moi")],
                "mot de passe",
            ),
        ] {
            let err = read(&vars).unwrap_err();
            assert!(err.contains(about), "{vars:?} → {err}");
        }
        let local = read(&[
            ("OVA_SMTP_HOST", "127.0.0.1"),
            clear,
            ("OVA_MAIL_FROM", "a@b.fr"),
        ]);
        assert_eq!(local.unwrap().smtp.unwrap().port, 25);
    }
}
