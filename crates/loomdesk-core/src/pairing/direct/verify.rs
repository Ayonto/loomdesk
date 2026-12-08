//! TLS 1.3 first contact. The invitation pins the listening device. A new
//! caller proves ownership of its certificate before presenting the invite;
//! the sharing user still approves that exact authenticated device.
use super::super::transport;
use crate::Identity;
use anyhow::Result;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error, RootCertStore, ServerConfig,
    SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::{
        WebPkiClientVerifier,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const ALPN: &[u8] = b"loomdesk/invite/2";
#[derive(Debug)]
struct Verify(Option<[u8; 32]>, rustls::crypto::WebPkiSupportedAlgorithms);
impl Verify {
    fn roots(&self, cert: &CertificateDer<'_>) -> Result<Arc<RootCertStore>, Error> {
        if let Some(pin) = self.0
            && pin != <[u8; 32]>::from(Sha256::digest(cert.as_ref()))
        {
            return Err(Error::General("Device fingerprint mismatch".into()));
        }
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone().into_owned())?;
        Ok(Arc::new(roots))
    }
}
// Both roles use rustls's signature verification, including CertificateVerify
// proof of possession. Only TLS 1.3 is negotiated.
macro_rules! signature_methods {
    () => {
        fn verify_tls12_signature(
            &self,
            _m: &[u8],
            _c: &CertificateDer<'_>,
            _s: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Err(Error::General("TLS 1.3 required".into()))
        }
        fn verify_tls13_signature(
            &self,
            m: &[u8],
            c: &CertificateDer<'_>,
            s: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            rustls::crypto::verify_tls13_signature(m, c, s, &self.1)
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.1.supported_schemes()
        }
    };
}
impl ServerCertVerifier for Verify {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let verifier = WebPkiServerVerifier::builder(self.roots(cert)?)
            .build()
            .map_err(|e| Error::General(e.to_string()))?;
        verifier.verify_server_cert(cert, chain, name, ocsp, now)
    }
    signature_methods!();
}
impl ClientCertVerifier for Verify {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        let verifier = WebPkiClientVerifier::builder(self.roots(cert)?)
            .build()
            .map_err(|e| Error::General(e.to_string()))?;
        verifier.verify_client_cert(cert, chain, now)
    }
    signature_methods!();
}
pub(super) fn server(id: &Identity, expected: Option<[u8; 32]>) -> Result<quinn::ServerConfig> {
    let builder = ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13]);
    let algorithms = builder.crypto_provider().signature_verification_algorithms;
    let mut tls = builder
        .with_client_cert_verifier(Arc::new(Verify(expected, algorithms)))
        .with_single_cert(vec![id.card.certificate()?], id.key().into())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    cfg.transport_config(transport(true));
    Ok(cfg)
}
pub(super) fn client(id: &Identity, pin: [u8; 32]) -> Result<quinn::ClientConfig> {
    let builder = ClientConfig::builder_with_protocol_versions(&[&rustls::version::TLS13]);
    let algorithms = builder.crypto_provider().signature_verification_algorithms;
    let mut tls = builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Verify(Some(pin), algorithms)))
        .with_client_auth_cert(vec![id.card.certificate()?], id.key().into())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut cfg = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(transport(true));
    Ok(cfg)
}
