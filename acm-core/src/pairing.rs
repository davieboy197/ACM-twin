//! Pairing, integrated from OpenDrop and TentaFlow.
//!
//! OpenDrop (AJChaikovsky/OpenDrop, Rust + Tauri): devices find each
//! other with mDNS, each device has an Ed25519 key, its ID is derived
//! from the public key, and pairing shows the same 6-digit code on both
//! screens — pairing only completes when both sides confirm it within
//! 60 seconds.
//!
//! TentaFlow (Slyb00ts/TentaFlow, Rust): first contact is a 6-digit PIN
//! pairing with Ed25519 key verification — once two nodes are paired
//! they trust each other.
//!
//! This module implements exactly that pattern, on top of the
//! `DeviceIdentity` already in this crate:
//! - a 6-digit pairing code, valid for 60 seconds, that both sides
//!   must confirm;
//! - a signed handshake: one side signs a fresh nonce, the other
//!   verifies it against the claimed device ID / public key.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rand::RngCore;
use std::time::{Duration, Instant};
use thiserror::Error;

use crate::device::DeviceId;
use crate::identity::DeviceIdentity;

#[derive(Debug, Error, PartialEq)]
pub enum PairingError {
    #[error("pairing code expired")]
    Expired,
    #[error("pairing code does not match")]
    Mismatch,
    #[error("handshake signature invalid")]
    BadHandshake,
}

/// A 6-digit pairing code, as shown on both devices.
///
/// Generated from OS randomness. Valid for 60 seconds, matching
/// OpenDrop's 60-second pairing window.
#[derive(Debug, Clone)]
pub struct PairingCode {
    code: String,
    created: Instant,
}

impl PairingCode {
    pub fn generate() -> Self {
        let mut bytes = [0u8; 4];
        OsRng.fill_bytes(&mut bytes);
        let n = u32::from_le_bytes(bytes) % 1_000_000;
        Self {
            code: format!("{n:06}"),
            created: Instant::now(),
        }
    }

    /// For tests / deterministic flows: build from a known number.
    pub fn from_number(n: u32) -> Self {
        Self {
            code: format!("{:06}", n % 1_000_000),
            created: Instant::now(),
        }
    }

    pub fn display(&self) -> &str {
        &self.code
    }

    pub fn is_expired(&self) -> bool {
        self.created.elapsed() > Duration::from_secs(60)
    }

    /// Both sides must show the same code and confirm within the window.
    pub fn confirm(&self, other_display: &str) -> Result<(), PairingError> {
        if self.is_expired() {
            return Err(PairingError::Expired);
        }
        if self.code == other_display {
            Ok(())
        } else {
            Err(PairingError::Mismatch)
        }
    }
}

/// A signed handshake: a fresh nonce, signed by the device that claims
/// to hold the key for `device_id`.
#[derive(Debug, Clone)]
pub struct SignedHandshake {
    pub device_id: DeviceId,
    pub public_key: [u8; 32],
    pub nonce: [u8; 32],
    pub signature: Vec<u8>,
}

impl DeviceIdentity {
    /// Sign a fresh nonce. The caller generates the nonce (usually the
    /// other side's challenge) and this proves possession of the key.
    pub fn sign_nonce(&self, nonce: &[u8; 32]) -> SignedHandshake {
        let signature = self.signing_key().sign(nonce);
        SignedHandshake {
            device_id: self.device_id(),
            public_key: self.public_key_bytes(),
            nonce: *nonce,
            signature: signature.to_bytes().to_vec(),
        }
    }
}

impl SignedHandshake {
    /// Verify the signature, and that the device ID is the hex of the
    /// public key — the same check as `SignedCapability::verify`.
    pub fn verify(&self) -> Result<(), PairingError> {
        let expected = DeviceId(crate::identity::hex_pubkey(&self.public_key));
        if expected != self.device_id {
            return Err(PairingError::BadHandshake);
        }
        let vk =
            VerifyingKey::from_bytes(&self.public_key).map_err(|_| PairingError::BadHandshake)?;
        let sig: [u8; 64] = self
            .signature
            .as_slice()
            .try_into()
            .map_err(|_| PairingError::BadHandshake)?;
        vk.verify(&self.nonce, &Signature::from_bytes(&sig))
            .map_err(|_| PairingError::BadHandshake)
    }
}

pub fn fresh_nonce() -> [u8; 32] {
    let mut nonce = [0u8; 32];
    OsRng.fill_bytes(&mut nonce);
    nonce
}

// Small accessors kept in identity.rs' spirit: the signing key stays
// private, but pairing needs to sign with it.
impl DeviceIdentity {
    pub(crate) fn signing_key(&self) -> &SigningKey {
        // This method exists only so pairing.rs can sign a nonce.
        // It is not part of the public API.
        self.signing_key_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_code_is_six_digits() {
        let code = PairingCode::generate();
        assert_eq!(code.display().len(), 6);
        assert!(code.display().chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn pairing_confirms_when_both_sides_match() {
        let a = PairingCode::from_number(123456);
        assert!(a.confirm("123456").is_ok());
    }

    #[test]
    fn pairing_rejects_mismatch() {
        let a = PairingCode::from_number(123456);
        assert_eq!(a.confirm("654321"), Err(PairingError::Mismatch));
    }

    #[test]
    fn signed_handshake_verifies() {
        let device = DeviceIdentity::generate();
        let handshake = device.sign_nonce(&fresh_nonce());
        assert!(handshake.verify().is_ok());
    }

    #[test]
    fn tampered_handshake_fails() {
        let device = DeviceIdentity::generate();
        let mut handshake = device.sign_nonce(&fresh_nonce());
        handshake.nonce[0] ^= 1;
        assert_eq!(handshake.verify(), Err(PairingError::BadHandshake));
    }

    #[test]
    fn handshake_with_wrong_device_id_fails() {
        let device = DeviceIdentity::generate();
        let mut handshake = device.sign_nonce(&fresh_nonce());
        handshake.device_id = DeviceId("not-the-key".into());
        assert_eq!(handshake.verify(), Err(PairingError::BadHandshake));
    }
}
