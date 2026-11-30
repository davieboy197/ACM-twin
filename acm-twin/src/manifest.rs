use acm_core::{DeviceId, TrustLevel};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::context::TwinContext;
use crate::identity::{hex, TwinError, TwinId};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A device your Twin has paired with. Trust is granted by the Twin
/// signing this list, not by the device claiming it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDevice {
    pub device_id: DeviceId,
    pub trust: TrustLevel,
    pub label: String,
    pub paired_at: u64,
}

impl PairedDevice {
    pub fn new(device_id: DeviceId, trust: TrustLevel, label: &str) -> Self {
        Self {
            device_id,
            trust,
            label: label.to_string(),
            paired_at: now_secs(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwinProfile {
    pub display_name: String,
    pub created_at: u64,
    pub version: u64,
}

impl TwinProfile {
    pub fn new(display_name: &str) -> Self {
        Self {
            display_name: display_name.to_string(),
            created_at: now_secs(),
            version: 1,
        }
    }
}

/// The exact bytes that get signed. Keeping this separate from
/// `TwinManifest` means verification re-serialises the same shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManifestPayload {
    twin_id: TwinId,
    recovery_public_key: [u8; 32],
    profile: TwinProfile,
    context: TwinContext,
    devices: Vec<PairedDevice>,
}

/// A signed snapshot of a Twin. This is what travels between devices.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TwinManifest {
    pub twin_id: TwinId,
    pub recovery_public_key: [u8; 32],
    pub profile: TwinProfile,
    pub context: TwinContext,
    pub devices: Vec<PairedDevice>,
    pub signature: Vec<u8>,
    pub recovery_signature: Option<Vec<u8>>,
}

impl TwinManifest {
    fn payload_bytes(
        twin_id: &TwinId,
        recovery_public_key: [u8; 32],
        profile: &TwinProfile,
        context: &TwinContext,
        devices: &[PairedDevice],
    ) -> Result<Vec<u8>, TwinError> {
        let payload = ManifestPayload {
            twin_id: twin_id.clone(),
            recovery_public_key,
            profile: profile.clone(),
            context: context.clone(),
            devices: devices.to_vec(),
        };
        serde_json::to_vec(&payload).map_err(|_| TwinError::Serialize)
    }

    pub fn sign(
        signing_key: &SigningKey,
        recovery_key: &SigningKey,
        twin_id: TwinId,
        recovery_public_key: [u8; 32],
        profile: TwinProfile,
        context: TwinContext,
        devices: Vec<PairedDevice>,
    ) -> Result<Self, TwinError> {
        let payload =
            Self::payload_bytes(&twin_id, recovery_public_key, &profile, &context, &devices)?;
        Ok(Self {
            twin_id,
            recovery_public_key,
            profile,
            context,
            devices,
            signature: signing_key.sign(&payload).to_bytes().to_vec(),
            recovery_signature: Some(recovery_key.sign(&payload).to_bytes().to_vec()),
        })
    }

    /// Sign with the recovery key only. Used when the main key is lost:
    /// the manifest has no valid main signature, but the recovery
    /// signature proves the same recovery key authorised it.
    pub fn sign_with_recovery_only(
        recovery_key: &SigningKey,
        twin_id: TwinId,
        recovery_public_key: [u8; 32],
        profile: TwinProfile,
        context: TwinContext,
        devices: Vec<PairedDevice>,
    ) -> Result<Self, TwinError> {
        let payload =
            Self::payload_bytes(&twin_id, recovery_public_key, &profile, &context, &devices)?;
        Ok(Self {
            twin_id,
            recovery_public_key,
            profile,
            context,
            devices,
            signature: Vec::new(),
            recovery_signature: Some(recovery_key.sign(&payload).to_bytes().to_vec()),
        })
    }

    fn payload(&self) -> Result<Vec<u8>, TwinError> {
        Self::payload_bytes(
            &self.twin_id,
            self.recovery_public_key,
            &self.profile,
            &self.context,
            &self.devices,
        )
    }

    fn verify_signature(
        public_key: &[u8; 32],
        payload: &[u8],
        signature: &[u8],
    ) -> Result<(), TwinError> {
        let vk = VerifyingKey::from_bytes(public_key).map_err(|_| TwinError::BadKey)?;
        let sig_bytes: [u8; 64] = signature.try_into().map_err(|_| TwinError::BadSignature)?;
        let sig = Signature::from_bytes(&sig_bytes);
        vk.verify(payload, &sig)
            .map_err(|_| TwinError::BadSignature)
    }

    /// Verify the main signature, and that the Twin ID matches the key
    /// that signed it. A manifest that was reissued by recovery alone
    /// has no main signature, so this returns `BadSignature` for it —
    /// use `verify_recovery` for that case.
    pub fn verify(&self) -> Result<(), TwinError> {
        // Twin ID must be the hex of the signing public key. We recover
        // that key from the ID itself, then verify against it.
        let id_bytes = crate::identity::unhex(&self.twin_id.0)?;
        let public_key: [u8; 32] = id_bytes.try_into().map_err(|_| TwinError::BadKey)?;
        if TwinId(hex(&public_key)) != self.twin_id {
            return Err(TwinError::IdMismatch);
        }
        let payload = self.payload()?;
        Self::verify_signature(&public_key, &payload, &self.signature)
    }

    /// Verify the recovery signature against the recovery public key
    /// embedded in the manifest.
    pub fn verify_recovery(&self) -> Result<(), TwinError> {
        let sig = self
            .recovery_signature
            .as_ref()
            .ok_or(TwinError::BadSignature)?;
        let payload = self.payload()?;
        Self::verify_signature(&self.recovery_public_key, &payload, sig)
    }

    /// A device is trusted only if it is in this signed list, paired.
    pub fn is_paired(&self, device_id: &DeviceId) -> bool {
        self.devices
            .iter()
            .any(|d| &d.device_id == device_id && d.trust != TrustLevel::Untrusted)
    }
}

/// A portable Twin export, for migration to a new device.
///
/// WARNING: contains both private keys in plain JSON. Anyone who gets
/// this file can impersonate the Twin. In this prototype it is the
/// honest, explicit form of migration. Real migration must encrypt it
/// with a key only the owner holds, and must never email it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TwinExport {
    pub signing_private_key: [u8; 32],
    pub recovery_private_key: [u8; 32],
    pub manifest: TwinManifest,
}

impl TwinExport {
    pub fn to_json(&self) -> Result<String, TwinError> {
        serde_json::to_string_pretty(self).map_err(|_| TwinError::Serialize)
    }

    pub fn from_json(json: &str) -> Result<Self, TwinError> {
        serde_json::from_str(json).map_err(|_| TwinError::Serialize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::TwinIdentity;

    fn sample_context() -> TwinContext {
        let mut ctx = TwinContext::new();
        ctx.set("pref.tone", "warm");
        ctx.set("fact.home_city", "Harlow");
        ctx
    }

    fn sample_devices() -> Vec<PairedDevice> {
        vec![PairedDevice::new(
            DeviceId("laptop-1".into()),
            TrustLevel::Paired,
            "laptop",
        )]
    }

    #[test]
    fn manifest_verifies_and_tamper_fails() {
        let twin = TwinIdentity::generate();
        let manifest = twin
            .sign_manifest(
                TwinProfile::new("David"),
                sample_context(),
                sample_devices(),
            )
            .unwrap();
        assert!(manifest.verify().is_ok());
        assert!(manifest.verify_recovery().is_ok());
        assert!(manifest.is_paired(&DeviceId("laptop-1".into())));
        assert!(!manifest.is_paired(&DeviceId("stranger".into())));

        let mut tampered = manifest.clone();
        tampered.context.set("pref.tone", "cold");
        assert_eq!(tampered.verify(), Err(TwinError::BadSignature));
    }

    #[test]
    fn export_import_roundtrip_preserves_twin() {
        let twin = TwinIdentity::generate();
        let manifest = twin
            .sign_manifest(TwinProfile::new("David"), sample_context(), vec![])
            .unwrap();
        let export = TwinExport {
            signing_private_key: twin.signing_private_key_bytes(),
            recovery_private_key: twin.recovery_private_key_bytes(),
            manifest,
        };
        let json = export.to_json().unwrap();
        let restored = TwinExport::from_json(&json).unwrap();
        assert!(restored.manifest.verify().is_ok());

        let rebuilt = crate::identity::TwinIdentity::from_private_keys(
            &restored.signing_private_key,
            &restored.recovery_private_key,
        )
        .unwrap();
        assert_eq!(rebuilt.twin_id(), twin.twin_id());
    }

    #[test]
    fn recovery_can_reissue_a_new_twin() {
        let twin = TwinIdentity::generate();
        let recovery_private = twin.recovery_private_key_bytes();
        let recovery_public = twin.recovery_public_key_bytes();

        let new_twin = TwinIdentity::generate();
        assert_ne!(new_twin.twin_id(), twin.twin_id());

        let reissued = TwinIdentity::reissue_with_recovery(
            &recovery_private,
            &new_twin,
            TwinProfile::new("David"),
            sample_context(),
            vec![],
        )
        .unwrap();

        // Same recovery key authorised the new Twin.
        assert_eq!(reissued.recovery_public_key, recovery_public);
        assert!(reissued.verify_recovery().is_ok());
        // No valid main signature on a recovery-only manifest.
        assert_eq!(reissued.verify(), Err(TwinError::BadSignature));
    }
}
