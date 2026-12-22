//! TLS configuration for the QUIC endpoints.
//!
//! The server presents a certificate; the client **pins** the server's exact
//! certificate (DER byte-for-byte) via a custom verifier. This gives real
//! TLS 1.3 confidentiality and a pinned identity without a CA, and crucially
//! without ever blindly accepting an unknown certificate. Signature checks
//! still run through the vetted `ring` provider.

use std::sync::Arc;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::NetError;

/// The ALPN protocol identifier Ova negotiates.
pub const ALPN: &[u8] = b"ova/1";

/// The `ring` crypto provider. We use `ring` deliberately (it needs no C
/// toolchain, unlike aws-lc-rs); `default_provider` is deprecated only because
/// `ring` has no post-quantum key exchange, which Ova does not require yet.
#[allow(deprecated)]
fn ring_provider() -> CryptoProvider {
    ring::default_provider()
}

/// A self-signed certificate and its private key, for development.
#[derive(Debug)]
pub struct DevIdentity {
    /// The certificate (also the value a client pins).
    pub cert_der: CertificateDer<'static>,
    /// The matching private key.
    pub key_der: PrivateKeyDer<'static>,
}

impl DevIdentity {
    /// The certificate DER a client must pin to connect (raw bytes, so callers
    /// need not depend on `rustls` types).
    #[must_use]
    pub fn pin(&self) -> Vec<u8> {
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

/// Generate a fresh self-signed identity for the given subject alt names.
///
/// # Errors
/// If certificate generation fails.
pub fn self_signed(subject_alt_names: Vec<String>) -> Result<DevIdentity, NetError> {
    let certified = rcgen::generate_simple_self_signed(subject_alt_names)
        .map_err(|e| NetError::Tls(e.to_string()))?;
    let cert_der = certified.cert.der().clone();
    let key_der = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()));
    Ok(DevIdentity { cert_der, key_der })
}

/// Build a QUIC server config presenting `id`'s certificate.
///
/// # Errors
/// If the TLS configuration is invalid.
pub fn server_config(id: &DevIdentity) -> Result<quinn::ServerConfig, NetError> {
    let provider = Arc::new(ring_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| NetError::Tls(e.to_string()))?
        .with_no_client_auth()
        .with_single_cert(vec![id.cert_der.clone()], id.key_der.clone_key())
        .map_err(|e| NetError::Tls(e.to_string()))?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let qsc = QuicServerConfig::try_from(tls).map_err(|e| NetError::Tls(e.to_string()))?;
    Ok(quinn::ServerConfig::with_crypto(Arc::new(qsc)))
}

/// Build a QUIC client config that trusts exactly the pinned certificate.
///
/// # Errors
/// If the TLS configuration is invalid.
pub fn client_config(pinned: CertificateDer<'static>) -> Result<quinn::ClientConfig, NetError> {
    let provider = Arc::new(ring_provider());
    let verifier = Arc::new(PinnedVerifier {
        pinned,
        provider: provider.clone(),
    });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| NetError::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let qcc = QuicClientConfig::try_from(tls).map_err(|e| NetError::Tls(e.to_string()))?;
    Ok(quinn::ClientConfig::new(Arc::new(qcc)))
}

/// A `rustls` verifier that accepts the server iff it presents one exact,
/// pre-shared certificate (certificate pinning). Signatures are still verified
/// through the crypto provider; only the trust decision is "is this the cert we
/// pinned?".
#[derive(Debug)]
struct PinnedVerifier {
    pinned: CertificateDer<'static>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.pinned.as_ref() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "server certificate does not match the pinned certificate".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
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
