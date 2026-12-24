//! TLS configuration for the QUIC endpoints.
//!
//! The server presents a self-signed certificate; the client **pins** it by
//! SHA-256 fingerprint. This gives real TLS 1.3 confidentiality and a pinned
//! identity without a certificate authority — the model SSH uses — and never
//! silently trusts an unknown certificate: a first contact goes through
//! [`crate::Client::probe`], which learns the fingerprint **without sending
//! anything**, so the user can compare it before any credential leaves the
//! machine.
//!
//! Keys are exchanged in the hybrid way: by the usual means, and by one that quantum
//! computers cannot undo. What is recorded today will not be read with one later.

use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use aws_lc_rs::{digest, hkdf, hmac};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{aws_lc_rs as aws_lc, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::NetError;

/// The ALPN protocol identifier Ova negotiates. It changes with every
/// incompatible protocol version, so mismatched peers fail during the handshake
/// with a clear error instead of misreading each other.
pub const ALPN: &[u8] = b"ova/2";

/// How many sessions the server remembers for fast reconnection.
const SESSION_CACHE: usize = 4096;

/// The cryptography of every connection, as those who write rustls advise it: nothing
/// here is chosen by us (ADR-0047).
pub(crate) fn cryptography() -> CryptoProvider {
    aws_lc::default_provider()
}

/// The SHA-256 fingerprint of a server certificate: what a client pins and what
/// two people compare to be sure they are talking to the same server.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// The fingerprint of a certificate in DER form.
    #[must_use]
    pub fn of(cert_der: &[u8]) -> Self {
        let digest = digest::digest(&digest::SHA256, cert_der);
        let mut out = [0u8; 32];
        out.copy_from_slice(digest.as_ref());
        Self(out)
    }

    /// 64 lowercase hexadecimal digits.
    #[must_use]
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Groups of four digits, easy to compare by eye or read aloud.
    #[must_use]
    pub fn grouped(&self) -> Vec<String> {
        self.0
            .chunks(2)
            .map(|c| c.iter().map(|b| format!("{b:02x}")).collect())
            .collect()
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({})", self.to_hex())
    }
}

impl FromStr for Fingerprint {
    type Err = NetError;

    /// Accepts the output of common tools: any case, with or without a
    /// `SHA256:` prefix, digits separated by `:`, spaces or dashes.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || NetError::Fingerprint(s.trim().to_string());
        let t = s.trim();
        let t = t
            .get(..7)
            .filter(|p| p.eq_ignore_ascii_case("sha256:"))
            .map_or(t, |p| &t[p.len()..]);
        let digits: Vec<u8> = t
            .chars()
            .filter(|c| !matches!(c, ':' | ' ' | '-'))
            .map(|c| c.to_digit(16).map(|d| d as u8))
            .collect::<Option<_>>()
            .ok_or_else(bad)?;
        let mut out = [0u8; 32];
        if digits.len() != 64 {
            return Err(bad());
        }
        for (i, pair) in digits.chunks(2).enumerate() {
            out[i] = pair[0] << 4 | pair[1];
        }
        Ok(Self(out))
    }
}

/// A server's certificate and private key.
pub struct Identity {
    /// The certificate, whose fingerprint clients pin.
    pub cert_der: CertificateDer<'static>,
    /// The matching private key.
    pub key_der: PrivateKeyDer<'static>,
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// The fingerprint clients pin.
    #[must_use]
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(self.cert_der.as_ref())
    }

    /// The certificate as DER bytes (for persisting the identity).
    #[must_use]
    pub fn cert_der_bytes(&self) -> Vec<u8> {
        self.cert_der.as_ref().to_vec()
    }

    /// The private key as PKCS#8 DER bytes (for persisting the identity).
    #[must_use]
    pub fn key_der_bytes(&self) -> Vec<u8> {
        self.key_der.secret_der().to_vec()
    }

    /// Reconstruct an identity from saved certificate + PKCS#8 key DER bytes.
    #[must_use]
    pub fn from_der(cert_der: Vec<u8>, key_pkcs8_der: Vec<u8>) -> Self {
        Self {
            cert_der: CertificateDer::from(cert_der),
            key_der: PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key_pkcs8_der)),
        }
    }
}

/// Generate a fresh self-signed identity for the given subject alt names, with a P-384
/// key: it will serve for years.
///
/// # Errors
/// If certificate generation fails.
pub fn self_signed(subject_alt_names: Vec<String>) -> Result<Identity, NetError> {
    let failed = |e: rcgen::Error| NetError::Tls(e.to_string());
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).map_err(failed)?;
    let cert = rcgen::CertificateParams::new(subject_alt_names)
        .and_then(|params| params.self_signed(&key))
        .map_err(failed)?;
    Ok(Identity {
        cert_der: cert.der().clone(),
        key_der: PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der())),
    })
}

/// So many derived bytes.
struct Bytes(usize);

impl hkdf::KeyType for Bytes {
    fn len(&self) -> usize {
        self.0
    }
}

/// Endpoint settings that survive a restart of the server, so that it can tell
/// the clients of its previous life at once that their connection is gone (a
/// "stateless reset", RFC 9000 §10.3) instead of leaving them to wait for a
/// timeout. Both keys come from the private key: there is nothing more to keep,
/// and nobody else can forge such a notice.
///
/// # Errors
/// If the keys cannot be derived.
pub(crate) fn lasting_endpoint(id: &Identity) -> Result<quinn::EndpointConfig, NetError> {
    let failed = |_| NetError::Tls("key derivation failed".into());
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, b"ova endpoint v1");
    let secret = salt.extract(id.key_der.secret_der());
    let reset = secret
        .expand(&[b"reset tokens"], hmac::HMAC_SHA256)
        .map_err(failed)?;
    let mut config = quinn::EndpointConfig::new(Arc::new(hmac::Key::from(reset)));
    let mut ids = [0u8; 8];
    secret
        .expand(&[b"connection ids"], Bytes(ids.len()))
        .and_then(|k| k.fill(&mut ids))
        .map_err(failed)?;
    let ids = u64::from_le_bytes(ids);
    config.cid_generator(move || Box::new(quinn_proto::HashedConnectionIdGenerator::from_key(ids)));
    Ok(config)
}

/// Build the TLS side of a server presenting `id`'s certificate.
///
/// Early data (0-RTT) is accepted, with sessions kept **in memory and usable
/// once**: rustls removes a session from the store as it resumes it, so a
/// recorded first flight cannot be replayed. (Stateless tickets would lose that
/// property, which is why no ticketer is configured.)
///
/// # Errors
/// If the TLS configuration is invalid.
pub(crate) fn server_crypto(id: &Identity) -> Result<QuicServerConfig, NetError> {
    QuicServerConfig::try_from(server_tls(id)?).map_err(|e| NetError::Tls(e.to_string()))
}

fn server_tls(id: &Identity) -> Result<rustls::ServerConfig, NetError> {
    let provider = Arc::new(cryptography());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| NetError::Tls(e.to_string()))?
        .with_no_client_auth()
        .with_single_cert(vec![id.cert_der.clone()], id.key_der.clone_key())
        .map_err(|e| NetError::Tls(e.to_string()))?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.session_storage = rustls::server::ServerSessionMemoryCache::new(SESSION_CACHE);
    tls.max_early_data_size = u32::MAX; // QUIC only allows "none" or this
    Ok(tls)
}

/// Which server certificate a client accepts.
#[derive(Debug, Clone)]
pub(crate) enum Trust {
    /// Exactly the certificate with this fingerprint.
    Pinned(Fingerprint),
    /// Any, recording which: only for [`crate::Client::probe`], which sends no
    /// application data.
    Learn(Arc<Mutex<Option<Fingerprint>>>),
}

/// Build the TLS side of a client.
///
/// # Errors
/// If the TLS configuration is invalid.
pub(crate) fn client_crypto(trust: Trust) -> Result<QuicClientConfig, NetError> {
    QuicClientConfig::try_from(client_tls(trust)?).map_err(|e| NetError::Tls(e.to_string()))
}

fn client_tls(trust: Trust) -> Result<rustls::ClientConfig, NetError> {
    let provider = Arc::new(cryptography());
    let learning = matches!(trust, Trust::Learn(_));
    let verifier = Arc::new(Verifier {
        trust,
        provider: provider.clone(),
    });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| NetError::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.enable_early_data = !learning;
    Ok(tls)
}

/// Decides whether a certificate is the expected one. Proof that the peer holds
/// the matching private key is checked separately, by the crypto provider.
#[derive(Debug)]
struct Verifier {
    trust: Trust,
    provider: Arc<CryptoProvider>,
}

/// The exact message of a pin mismatch, recognised by [`NetError::from`].
pub(crate) const MISMATCH: &str = "certificate does not match the pinned fingerprint";

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let presented = Fingerprint::of(end_entity.as_ref());
        match &self.trust {
            Trust::Pinned(expected) if *expected == presented => {
                Ok(ServerCertVerified::assertion())
            }
            Trust::Pinned(_) => Err(rustls::Error::General(MISMATCH.into())),
            Trust::Learn(seen) => {
                *seen.lock().unwrap_or_else(|p| p.into_inner()) = Some(presented);
                Ok(ServerCertVerified::assertion())
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        // QUIC is TLS 1.3 only.
        Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::ServerDoesNotSupportTls12Or13,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fingerprint_matches_openssl() {
        // printf 'abc' | sha256sum
        assert_eq!(
            Fingerprint::of(b"abc").to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn fingerprints_parse_however_they_were_copied() {
        let fp = Fingerprint::of(b"abc");
        let hex = fp.to_hex();
        let colons: Vec<String> = hex
            .as_bytes()
            .chunks(2)
            .map(|c| String::from_utf8_lossy(c).to_uppercase())
            .collect();
        for form in [
            hex.clone(),
            fp.grouped().join(" "),
            colons.join(":"),
            format!("sha256:{hex}"),
            format!("  SHA256:{hex}\n"),
        ] {
            assert_eq!(form.parse::<Fingerprint>().unwrap(), fp, "{form}");
        }
        assert_eq!(fp.grouped().len(), 16);
        for bad in [
            "",
            "abc",
            &hex[..63],
            &format!("{hex}0"),
            "é".repeat(64).as_str(),
        ] {
            assert!(bad.parse::<Fingerprint>().is_err(), "{bad}");
        }
    }

    /// Have a client and a server meet without a network. Returns the client's side.
    fn meet(id: &Identity) -> rustls::ClientConnection {
        let ours = client_tls(Trust::Pinned(id.fingerprint())).unwrap();
        let name = ServerName::try_from("ova").unwrap();
        let mut client = rustls::ClientConnection::new(Arc::new(ours), name).unwrap();
        let theirs = server_tls(id).unwrap();
        let mut server = rustls::ServerConnection::new(Arc::new(theirs)).unwrap();
        while client.is_handshaking() || server.is_handshaking() {
            let mut sent = Vec::new();
            client.write_tls(&mut sent).unwrap();
            server.read_tls(&mut sent.as_slice()).unwrap();
            server.process_new_packets().unwrap();
            let mut sent = Vec::new();
            server.write_tls(&mut sent).unwrap();
            client.read_tls(&mut sent.as_slice()).unwrap();
            client.process_new_packets().unwrap();
        }
        client
    }

    #[test]
    fn what_is_said_today_cannot_be_read_with_a_quantum_computer_later() {
        let client = meet(&self_signed(vec!["ova".into()]).unwrap());
        let group = client.negotiated_key_exchange_group().unwrap().name();
        assert_eq!(group, rustls::NamedGroup::X25519MLKEM768);
    }

    #[test]
    fn a_server_made_by_an_earlier_version_keeps_its_fingerprint() {
        // They were given another kind of key.
        let old = rcgen::generate_simple_self_signed(vec!["ova".into()]).unwrap();
        assert!(old.key_pair.is_compatible(&rcgen::PKCS_ECDSA_P256_SHA256));
        let der = old.cert.der().to_vec();
        let fingerprint = Fingerprint::of(&der);
        let id = Identity::from_der(der, old.key_pair.serialize_der());
        assert_eq!(id.fingerprint(), fingerprint);
        lasting_endpoint(&id).unwrap();
        meet(&id);
    }

    #[test]
    fn a_private_key_never_prints_itself() {
        let id = self_signed(vec!["localhost".into()]).unwrap();
        let shown = format!("{id:?}");
        assert!(shown.contains("fingerprint"));
        assert!(!shown.to_lowercase().contains("key"), "{shown}");
        let again = Identity::from_der(id.cert_der_bytes(), id.key_der_bytes());
        assert_eq!(again.fingerprint(), id.fingerprint());
    }
}
