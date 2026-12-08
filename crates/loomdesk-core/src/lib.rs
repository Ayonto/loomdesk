//! Device identities and one-shot, direct QUIC pairing.
pub mod desktop;
mod pairing;
pub use pairing::direct;

use anyhow::{Result, ensure};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use pairing::{
    Invitation, Listener, PendingDesktop, Session, WorkflowChannel, Workflows, connect,
    view_desktop, view_with_workflows,
};
const DEVICE_NAME: &str = "loomdesk.invalid";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceCard {
    certificate: String,
}

impl DeviceCard {
    fn certificate(&self) -> Result<CertificateDer<'static>> {
        ensure!(
            self.certificate.len() <= 16_384,
            "oversized device certificate"
        );
        Ok(hex::decode(&self.certificate)?.into())
    }

    /// SHA-256 of the entire self-signed device certificate, in lowercase hex.
    pub fn fingerprint(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(self.certificate()?.as_ref())))
    }
}

// This representation contains the private key. Persist only under OS encryption.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    card: DeviceCard,
    private_key: Vec<u8>,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec![DEVICE_NAME.to_owned()])?;
        Ok(Self {
            card: DeviceCard {
                certificate: hex::encode(cert.der()),
            },
            private_key: signing_key.serialize_der(),
        })
    }

    fn key(&self) -> PrivatePkcs8KeyDer<'static> {
        self.private_key.clone().into()
    }

    pub fn card(&self) -> &DeviceCard {
        &self.card
    }
}
