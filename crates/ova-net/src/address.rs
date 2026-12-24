//! Server addresses as people type and share them.
//!
//! Accepted forms: `host`, `host:port`, an IPv4 or bracketed IPv6 address with
//! or without port, and the full invitation link a server prints at startup:
//!
//! ```text
//! ova://chat.example.org:25565#a1b2…   (address + certificate fingerprint)
//! ```
//!
//! A link carries the fingerprint, so whoever receives it over a trusted channel
//! connects with a verified identity and nothing left to confirm.

use std::fmt;
use std::str::FromStr;

use crate::tls::Fingerprint;
use crate::NetError;

/// The port an Ova server listens on unless told otherwise.
pub const DEFAULT_PORT: u16 = 25565;

/// Scheme of an invitation link.
const SCHEME: &str = "ova://";

/// Where a server is, and optionally which certificate it must present.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerAddr {
    /// Host name or IP address (IPv6 without brackets).
    pub host: String,
    /// UDP port.
    pub port: u16,
    /// The expected certificate, when it came with the address.
    pub fingerprint: Option<Fingerprint>,
}

impl ServerAddr {
    /// An address without a known fingerprint.
    #[must_use]
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            fingerprint: None,
        }
    }

    /// The shareable link form.
    #[must_use]
    pub fn link(&self) -> String {
        match &self.fingerprint {
            Some(f) => format!("{SCHEME}{self}#{}", f.to_hex()),
            None => format!("{SCHEME}{self}"),
        }
    }

    /// Resolve to socket addresses.
    ///
    /// # Errors
    /// If the name does not resolve.
    pub async fn resolve(&self) -> Result<Vec<std::net::SocketAddr>, NetError> {
        let found: Vec<_> = tokio::net::lookup_host((self.host.as_str(), self.port))
            .await
            .map_err(|e| NetError::Resolve(self.host.clone(), e.to_string()))?
            .collect();
        if found.is_empty() {
            return Err(NetError::Resolve(
                self.host.clone(),
                "aucune adresse".into(),
            ));
        }
        Ok(found)
    }
}

/// `host:port`, bracketing IPv6.
impl fmt::Display for ServerAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

impl FromStr for ServerAddr {
    type Err = NetError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = |why: &str| NetError::Address(s.trim().to_string(), why.to_string());
        let rest = s.trim();
        let rest = rest.strip_prefix(SCHEME).unwrap_or(rest);
        let (place, fingerprint) = match rest.split_once('#') {
            Some((p, f)) => (p, Some(f.parse::<Fingerprint>()?)),
            None => (rest, None),
        };
        let place = place.trim_end_matches('/');
        let (host, port) = if let Some(inner) = place.strip_prefix('[') {
            // [ipv6] or [ipv6]:port
            let (host, tail) = inner
                .split_once(']')
                .ok_or_else(|| bad("crochet non fermé"))?;
            match tail.strip_prefix(':') {
                Some(p) => (host, Some(p)),
                None if tail.is_empty() => (host, None),
                None => return Err(bad("texte inattendu après l'adresse")),
            }
        } else if place.matches(':').count() > 1 {
            // Only a bare IPv6 address has that many.
            let ip = place.split('%').next().unwrap_or(place);
            if ip.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(bad("trop de « : »"));
            }
            (place, None)
        } else {
            match place.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (place, None),
            }
        };
        let port = match port {
            Some(p) => p
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| bad("port invalide"))?,
            None => DEFAULT_PORT,
        };
        let legal = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '%');
        if host.is_empty() || host.len() > 253 || !host.chars().all(legal) {
            return Err(bad("nom de serveur invalide"));
        }
        Ok(Self {
            host: host.to_string(),
            port,
            fingerprint,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> ServerAddr {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn accepts_every_way_people_write_an_address() {
        assert_eq!(parse("example.org"), ServerAddr::new("example.org", 25565));
        assert_eq!(parse(" example.org:4000 ").port, 4000);
        assert_eq!(parse("82.66.160.4:25565").host, "82.66.160.4");
        assert_eq!(parse("::1"), ServerAddr::new("::1", 25565));
        assert_eq!(parse("[2001:db8::1]:9"), ServerAddr::new("2001:db8::1", 9));
        assert_eq!(parse("[::1]").port, 25565);
        assert_eq!(parse("ova://example.org:1/").host, "example.org");
    }

    #[test]
    fn a_link_carries_its_fingerprint_and_round_trips() {
        let fp = Fingerprint::of(b"certificat");
        for host in ["example.org", "2001:db8::1"] {
            let addr = ServerAddr {
                host: host.into(),
                port: 4433,
                fingerprint: Some(fp),
            };
            assert_eq!(parse(&addr.link()), addr);
        }
    }

    #[test]
    fn rejects_nonsense() {
        for s in [
            "",
            ":",
            ":25565",
            "host:",
            "host:0",
            "a:b:c",
            "host:70000",
            "host:abc",
            "[::1",
            "[::1]x",
            "ho st",
            "ova://host#zz",
            "a/b",
        ] {
            assert!(s.parse::<ServerAddr>().is_err(), "{s:?} accepted");
        }
    }
}
