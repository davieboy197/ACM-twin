use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::device::{Capability, DeviceId};

#[derive(Debug, Error, PartialEq)]
pub enum IdentityError {
    #[error("signature verification failed")]
    BadSignature,
    #[error("malformed public key")]
    BadKey,
    #[error("serialization failed")]
    Serialize,
}

/// A device's long-term signing identity.
/// Note: the private key lives in memory here. Production must use the OS keychain.
pub struct DeviceIdentity {
    signing_key: SigningKey,
}

impl DeviceIdentity {
    pub fn generate() -> Self {
        Self {
            signing_key: SigningKey::generate(&mut OsRng),
        }
    }

    pub fn device_id(&self) -> DeviceId {
        // Use the hex of the public key as the ID.
        DeviceId(hex(self.signing_key.verifying_key().as_bytes()))
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        *self.signing_key.verifying_key().as_bytes()
    }

    pub(crate) fn signing_key_ref(&self) -> &SigningKey {
        &self.signing_key
    }

    /// Sign a capability advertisement.
    pub fn sign_capability(
        &self,
        capability: Capability,
    ) -> Result<SignedCapability, IdentityError> {
        let payload = serde_json::to_vec(&capability).map_err(|_| IdentityError::Serialize)?;
        let signature = self.signing_key.sign(&payload);
        Ok(SignedCapability {
            device_id: self.device_id(),
            public_key: self.public_key_bytes(),
            capability,
            signature: signature.to_bytes().to_vec(),
        })
    }
}

/// A capability advertisement that anyone can verify, using the key inside it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedCapability {
    pub device_id: DeviceId,
    pub public_key: [u8; 32],
    pub capability: Capability,
    pub signature: Vec<u8>,
}

impl SignedCapability {
    /// Verifies the signature and that the device_id matches the public key.
    /// Verifying the key inside the message only proves internal consistency.
    /// Whether to trust this key is a separate decision (pairing).
    pub fn verify(&self) -> Result<(), IdentityError> {
        let expected_id = DeviceId(hex(&self.public_key));
        if expected_id != self.device_id {
            return Err(IdentityError::BadKey);
        }

        let vk = VerifyingKey::from_bytes(&self.public_key).map_err(|_| IdentityError::BadKey)?;
        let payload = serde_json::to_vec(&self.capability).map_err(|_| IdentityError::Serialize)?;

        let sig_bytes: [u8; 64] = self
            .signature
            .as_slice()
            .try_into()
            .map_err(|_| IdentityError::BadSignature)?;
        let sig = Signature::from_bytes(&sig_bytes);

        vk.verify(&payload, &sig)
            .map_err(|_| IdentityError::BadSignature)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Hex of a public key, as used for a device ID. Shared with pairing.
pub(crate) fn hex_pubkey(bytes: &[u8; 32]) -> String {
    hex(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Capability;

    fn sample_cap() -> Capability {
        Capability {
            device_name: "laptop".into(),
            cpu_cores: 8,
            ram_gb: 16.0,
            has_npu: false,
            battery_percent: None,
            plugged_in: true,
        }
    }

    #[test]
    fn signed_capability_verifies() {
        let id = DeviceIdentity::generate();
        let signed = id.sign_capability(sample_cap()).unwrap();
        assert!(signed.verify().is_ok());
    }

    #[test]
    fn tampered_capability_fails() {
        let id = DeviceIdentity::generate();
        let mut signed = id.sign_capability(sample_cap()).unwrap();
        signed.capability.ram_gb = 1024.0;
        assert_eq!(signed.verify(), Err(IdentityError::BadSignature));
    }

    #[test]
    fn mismatched_device_id_fails() {
        let id = DeviceIdentity::generate();
        let mut signed = id.sign_capability(sample_cap()).unwrap();
        signed.device_id = DeviceId("not-the-key".into());
        assert_eq!(signed.verify(), Err(IdentityError::BadKey));
    }
}
