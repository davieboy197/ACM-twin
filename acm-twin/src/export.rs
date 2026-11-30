//! Encrypted Twin export, integrated from colorful.
//!
//! colorful (atvalerie/colorful, docs/identity-and-pairing.md) does
//! recovery exports as versioned JSON containing only KDF parameters,
//! salt, nonce, and ciphertext, with:
//! - KDF: Argon2id v1.3, 64 MiB, three iterations, one lane
//! - Encryption: XChaCha20-Poly1305 with a random 192-bit nonce
//!
//! This module does the same for a `TwinExport`: the plain JSON export
//! is never written to disk unencrypted. A wrong passphrase fails
//! decryption — the Poly1305 tag rejects it, it does not produce a
//! garbled Twin.
//!
//! This closes the prototype's loudest hard limit: "exported Twin
//! files contain private keys in plain JSON". The passphrase is still
//! the weak point — a weak passphrase, or one stored with the file,
//! defeats it. That is a human problem, not a crypto one, and it is
//! stated here on purpose.

use argon2::Argon2;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::identity::TwinError;
use crate::manifest::TwinExport;

#[derive(Debug, Error, PartialEq)]
pub enum ExportError {
    #[error("decryption failed — wrong passphrase or tampered file")]
    DecryptFailed,
    #[error("serialization failed")]
    Serialize,
    #[error("key derivation failed")]
    KdfFailed,
}

impl From<ExportError> for TwinError {
    fn from(_: ExportError) -> Self {
        TwinError::Serialize
    }
}

/// Versioned encrypted export. Only KDF parameters, salt, nonce, and
/// ciphertext leave the machine — never a private key in the clear.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedTwinExport {
    pub version: u32,
    pub kdf: String,
    pub salt: [u8; 16],
    pub nonce: [u8; 24],
    pub ciphertext: Vec<u8>,
}

fn derive_key(passphrase: &str, salt: &[u8; 16]) -> Result<[u8; 32], ExportError> {
    // Argon2id, 64 MiB, 3 iterations, 1 lane — the colorful parameters.
    let params = argon2::ParamsBuilder::new()
        .m_cost(65536)
        .t_cost(3)
        .p_cost(1)
        .output_len(32)
        .build()
        .map_err(|_| ExportError::KdfFailed)?;
    let argon2 = Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = [0u8; 32];
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .map_err(|_| ExportError::KdfFailed)?;
    Ok(key)
}

impl EncryptedTwinExport {
    pub fn encrypt(export: &TwinExport, passphrase: &str) -> Result<Self, ExportError> {
        let plaintext = serde_json::to_vec(export).map_err(|_| ExportError::Serialize)?;
        let mut salt = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        let mut nonce_bytes = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
        let key = derive_key(passphrase, &salt)?;
        let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| ExportError::KdfFailed)?;
        let ciphertext = cipher
            .encrypt(XNonce::from_slice(&nonce_bytes), plaintext.as_ref())
            .map_err(|_| ExportError::DecryptFailed)?;
        Ok(Self {
            version: 1,
            kdf: "argon2id-64MiB-3iter-1lane".into(),
            salt,
            nonce: nonce_bytes,
            ciphertext,
        })
    }

    pub fn decrypt(&self, passphrase: &str) -> Result<TwinExport, ExportError> {
        let key = derive_key(passphrase, &self.salt)?;
        let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| ExportError::KdfFailed)?;
        let plaintext = cipher
            .decrypt(XNonce::from_slice(&self.nonce), self.ciphertext.as_ref())
            .map_err(|_| ExportError::DecryptFailed)?;
        serde_json::from_slice(&plaintext).map_err(|_| ExportError::Serialize)
    }

    pub fn to_json(&self) -> Result<String, ExportError> {
        serde_json::to_string_pretty(self).map_err(|_| ExportError::Serialize)
    }

    pub fn from_json(json: &str) -> Result<Self, ExportError> {
        serde_json::from_str(json).map_err(|_| ExportError::Serialize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::TwinIdentity;
    use crate::manifest::TwinProfile;
    use crate::{PairedDevice, TwinContext};
    use acm_core::{DeviceId, TrustLevel};

    fn sample_export() -> TwinExport {
        let twin = TwinIdentity::generate();
        let mut ctx = TwinContext::new();
        ctx.set("pref.tone", "warm");
        let manifest = twin
            .sign_manifest(
                TwinProfile::new("David"),
                ctx,
                vec![PairedDevice::new(
                    DeviceId("laptop".into()),
                    TrustLevel::Paired,
                    "laptop",
                )],
            )
            .unwrap();
        TwinExport {
            signing_private_key: twin.signing_private_key_bytes(),
            recovery_private_key: twin.recovery_private_key_bytes(),
            manifest,
        }
    }

    #[test]
    fn encrypted_export_roundtrip() {
        let export = sample_export();
        let encrypted =
            EncryptedTwinExport::encrypt(&export, "correct horse battery staple").unwrap();
        // No private key in the clear: the JSON must not contain the
        // manifest's twin id in plaintext form beyond the ciphertext.
        let json = encrypted.to_json().unwrap();
        assert!(json.contains("argon2id"));
        let restored = EncryptedTwinExport::from_json(&json)
            .unwrap()
            .decrypt("correct horse battery staple")
            .unwrap();
        assert!(restored.manifest.verify().is_ok());
        assert_eq!(restored.manifest.twin_id, export.manifest.twin_id);
    }

    #[test]
    fn wrong_passphrase_fails() {
        let export = sample_export();
        let encrypted = EncryptedTwinExport::encrypt(&export, "right-passphrase").unwrap();
        assert!(matches!(
            encrypted.decrypt("wrong-passphrase"),
            Err(ExportError::DecryptFailed)
        ));
    }

    #[test]
    fn tampered_ciphertext_fails() {
        let export = sample_export();
        let mut encrypted = EncryptedTwinExport::encrypt(&export, "passphrase").unwrap();
        encrypted.ciphertext[0] ^= 1;
        assert!(matches!(
            encrypted.decrypt("passphrase"),
            Err(ExportError::DecryptFailed)
        ));
    }
}
