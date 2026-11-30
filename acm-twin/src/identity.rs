use ed25519_dalek::{SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::context::TwinContext;
use crate::manifest::{PairedDevice, TwinManifest, TwinProfile};

#[derive(Debug, Error, PartialEq)]
pub enum TwinError {
    #[error("signature verification failed")]
    BadSignature,
    #[error("malformed public key")]
    BadKey,
    #[error("malformed private key")]
    BadPrivateKey,
    #[error("serialization failed")]
    Serialize,
    #[error("twin id does not match the signing key")]
    IdMismatch,
}

/// The Twin ID is the hex of the Twin's public key. No central registry:
/// anyone can recompute it from the key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TwinId(pub String);

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Result<Vec<u8>, TwinError> {
    if !s.len().is_multiple_of(2) {
        return Err(TwinError::BadKey);
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| TwinError::BadKey))
        .collect()
}

/// A Twin's long-term identity.
///
/// Two keys, kept separate on purpose:
/// - `signing_key`: the day-to-day Twin key. Losing it means re-keying.
/// - `recovery_key`: only for recovery / re-keying. It never signs
///   ordinary work. If it leaks, an attacker can reissue your Twin.
///
/// Both keys live in memory in this prototype. Production must use the
/// OS keychain / secure enclave, and must never export them in plain JSON.
pub struct TwinIdentity {
    signing_key: SigningKey,
    recovery_key: SigningKey,
}

impl TwinIdentity {
    pub fn generate() -> Self {
        Self {
            signing_key: SigningKey::generate(&mut OsRng),
            recovery_key: SigningKey::generate(&mut OsRng),
        }
    }

    /// Rebuild an identity from exported private-key bytes.
    /// Used only for migration / import. The caller must have obtained
    /// these bytes through a trusted channel.
    pub fn from_private_keys(
        signing_bytes: &[u8; 32],
        recovery_bytes: &[u8; 32],
    ) -> Result<Self, TwinError> {
        Ok(Self {
            signing_key: SigningKey::from_bytes(signing_bytes),
            recovery_key: SigningKey::from_bytes(recovery_bytes),
        })
    }

    pub fn twin_id(&self) -> TwinId {
        TwinId(hex(self.signing_key.verifying_key().as_bytes()))
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        *self.signing_key.verifying_key().as_bytes()
    }

    pub fn recovery_public_key_bytes(&self) -> [u8; 32] {
        *self.recovery_key.verifying_key().as_bytes()
    }

    pub fn signing_private_key_bytes(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    pub fn recovery_private_key_bytes(&self) -> [u8; 32] {
        self.recovery_key.to_bytes()
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    /// Sign arbitrary bytes with the Twin's signing key — used
    /// by Twin Memory entries. The caller decides what the bytes
    /// mean; the signature only proves this Twin signed them.
    pub fn sign_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        use ed25519_dalek::Signer;
        self.signing_key.sign(bytes).to_bytes().to_vec()
    }

    /// Sign a manifest for this Twin. Also adds a recovery signature,
    /// so continuity can later be proven by the recovery key alone.
    pub fn sign_manifest(
        &self,
        profile: TwinProfile,
        context: TwinContext,
        devices: Vec<PairedDevice>,
    ) -> Result<TwinManifest, TwinError> {
        TwinManifest::sign(
            &self.signing_key,
            &self.recovery_key,
            self.twin_id(),
            self.recovery_public_key_bytes(),
            profile,
            context,
            devices,
        )
    }

    /// Reissue a Twin after the main key is lost, using the recovery key.
    ///
    /// The new Twin gets a new Twin ID, but the manifest carries the
    /// recovery signature over the new payload, and the same recovery
    /// public key, so a device that knew the old Twin can check:
    /// "the same recovery key authorised this new Twin".
    ///
    /// This is a prototype of the hardest Twin operation. It does not
    /// solve revocation on its own: old devices must be told to trust
    /// the new ID, and the old key must be treated as compromised.
    pub fn reissue_with_recovery(
        recovery_private_key: &[u8; 32],
        new_identity: &TwinIdentity,
        profile: TwinProfile,
        context: TwinContext,
        devices: Vec<PairedDevice>,
    ) -> Result<TwinManifest, TwinError> {
        let recovery_key = SigningKey::from_bytes(recovery_private_key);
        // Keep the *old* recovery public key in the manifest, so the
        // recovery signature can be checked against it. The new Twin
        // gets a new main key, but the same recovery key authorises it.
        let recovery_public_key = *recovery_key.verifying_key().as_bytes();
        TwinManifest::sign_with_recovery_only(
            &recovery_key,
            new_identity.twin_id(),
            recovery_public_key,
            profile,
            context,
            devices,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twin_id_is_hex_of_public_key() {
        let twin = TwinIdentity::generate();
        let id = twin.twin_id();
        assert_eq!(id.0.len(), 64);
        assert_eq!(unhex(&id.0).unwrap(), twin.public_key_bytes().to_vec());
    }

    #[test]
    fn two_twins_have_different_ids() {
        assert_ne!(
            TwinIdentity::generate().twin_id(),
            TwinIdentity::generate().twin_id()
        );
    }
}
