//! Presence attestation between paired devices.
//!
//! The scenario: one device knows another device is in the room, and the
//! owner's face or voice is enough for it to say yes. This module is the
//! signed statement that travels between the devices — nothing more.
//!
//! # Trust rules
//!
//! 1. **Attestations only come from paired devices.** An attestation is
//!    accepted only if the attesting device is in the verifier's own
//!    signed paired-device list. A stranger's signature, however valid,
//!    means nothing here.
//! 2. **A device vouches only for its own owner.** The attester Twin id
//!    and the owner Twin id in an attestation must be identical.
//!    `issue_attestation` refuses to issue an attestation for any other
//!    Twin, and `verify_attestation` refuses one that tries.
//! 3. **Attestations are short-lived.** Validity is capped at
//!    [`MAX_VALIDITY_SECS`] (10 minutes) at issue time, and expired
//!    attestations are rejected at verify time.
//! 4. **Revoked devices' attestations are refused.** The caller passes
//!    the already-resolved set of revoked Twin ids; this module does not
//!    own or fetch the revocation list.
//! 5. **No biometric data anywhere.** The method is a plain label such
//!    as `"os-biometric"` — never a face template, voiceprint, or any
//!    biometric sample. This module never sees, stores, or transmits
//!    biometric data, and it performs no biometric check itself.
//!
//! # What this module does NOT do
//!
//! - **No biometric check.** The caller (the OS-biometric keychain gate)
//!   performs the local owner check and hands this module a
//!   [`LocalOwnerCheck`] saying it passed. This module takes that claim
//!   as an input and checks only that it is fresh and that its method
//!   label is one this module recognises.
//! - **No proximity proof.** The proximity fields ([`Proximity`]) are
//!   data supplied by the transport: the transport discovered the peer
//!   (mDNS / iroh) and observed which endpoint the attestation arrived
//!   from. This module records those fields and signs over them, but it
//!   cannot prove two devices are in the same room — only the transport
//!   can observe that. A signed attestation from a paired device is
//!   trusted because the paired device is trusted, not because this
//!   module measured distance.
//! - **No pairing, no revocation list.** The caller passes the paired
//!   list (from its own signed [`TwinManifest`]) and the revoked set
//!   (resolved by the revocation module) as plain parameters.
//!
//! # Decoupling
//!
//! This module depends only on what already exists in `acm-twin`
//! ([`TwinIdentity`], [`TwinId`], [`PairedDevice`]) plus
//! `std` / `serde` / `ed25519-dalek`. It does not import the keychain
//! biometric gate, the revocation module, or any `acm-net` transport
//! code. The coordinator wires those pieces together afterwards.
//!
//! [`TwinManifest`]: crate::manifest::TwinManifest

use acm_core::{DeviceId, TrustLevel};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::identity::{unhex, TwinId, TwinIdentity};
use crate::manifest::PairedDevice;

/// Longest an attestation may live: 10 minutes. Presence is a
/// right-now claim; anything older is stale by definition.
pub const MAX_VALIDITY_SECS: u64 = 600;

/// How fresh the local owner check must be when the attestation is
/// issued: the OS biometric gate must have passed within 2 minutes.
pub const MAX_CHECK_AGE_SECS: u64 = 120;

/// Clock skew tolerated between devices when checking `issued_at`.
pub const MAX_CLOCK_SKEW_SECS: u64 = 60;

/// Method labels this module recognises. The list is deliberately
/// closed: a new method must be added here on purpose, with a review
/// of what it actually proves. `"os-biometric"` means "the operating
/// system confirmed the owner locally (face / voice / fingerprint
/// unlock, as the platform provides it)". It is a label only — no
/// biometric data of any kind is attached to it.
pub const KNOWN_METHODS: &[&str] = &["os-biometric"];

/// The exact bytes that get signed. The format string is part of the
/// signed payload: changing it invalidates old signatures, which is
/// the point — a signature must not verify against a different
/// meaning of the same bytes.
// The eight signed fields are the attestation's whole meaning;
// bundling them into a struct would only move the count elsewhere.
#[allow(clippy::too_many_arguments)]
fn payload_bytes(
    attester: &TwinId,
    owner: &TwinId,
    issued_at: u64,
    expires_at: u64,
    method: &str,
    device_id: &DeviceId,
    peer_endpoint_id: &str,
    transport: &str,
) -> Vec<u8> {
    format!(
        "presence-attestation-v1|{}|{}|{}|{}|{}|{}|{}|{}",
        attester.0,
        owner.0,
        issued_at,
        expires_at,
        method,
        device_id.0,
        peer_endpoint_id,
        transport
    )
    .into_bytes()
}

/// Errors from presence attestation. Verification never returns a bare
/// bool: the caller gets the precise reason an attestation was refused.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum AttestationError {
    #[error("an attestation may only be issued for the attester's own Twin")]
    WrongOwner,
    #[error("unknown or empty owner-check method label")]
    MethodUnknown,
    #[error("the transport label must not be empty")]
    InvalidTransport,
    #[error("the local owner check is stale or in the future")]
    StaleOwnerCheck,
    #[error("validity must be between 1 and {MAX_VALIDITY_SECS} seconds")]
    InvalidValidity,
    #[error("the attesting device is not in the caller's paired-device list")]
    NotPaired,
    #[error("the attester Twin is revoked")]
    Revoked,
    #[error("the attestation has expired")]
    Expired,
    #[error("the attestation claims to be issued in the future")]
    NotYetValid,
    #[error("the attestation signature does not verify against the attester's key")]
    BadSignature,
    #[error("the attester Twin id is not a valid public key")]
    BadKey,
}

/// Proof that the local owner check passed, produced by the caller.
///
/// The caller is the OS-biometric keychain gate: it asks the platform
/// to verify the owner (face / voice unlock) and, if the platform says
/// yes, hands this module a `LocalOwnerCheck`. This struct carries
/// only the method label and the time — never any biometric data.
/// This module never performs a biometric check itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalOwnerCheck {
    /// Plain label, e.g. `"os-biometric"`. Must be in [`KNOWN_METHODS`].
    pub method: String,
    /// Unix seconds when the OS gate reported the owner verified.
    pub verified_at: u64,
}

impl LocalOwnerCheck {
    pub fn new(method: &str, verified_at: u64) -> Self {
        Self {
            method: method.to_string(),
            verified_at,
        }
    }
}

/// Proximity / transport info, supplied by the transport layer.
///
/// This is recorded data, not a proof: the transport discovered the
/// peer and observed the endpoint the attestation came from. This
/// module signs over these fields so they cannot be altered after
/// signing, but it cannot itself verify that two devices are in the
/// same room — that observation belongs to the transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proximity {
    /// The attesting device, as recorded in the paired-device list.
    pub device_id: DeviceId,
    /// Transport-level endpoint id observed when the attestation
    /// arrived (e.g. the iroh endpoint id). May be empty when the
    /// attestation was produced locally rather than received over a
    /// transport.
    pub peer_endpoint_id: String,
    /// Transport label, e.g. `"iroh"` or `"mdns-lan"`.
    pub transport: String,
}

impl Proximity {
    pub fn new(device_id: DeviceId, peer_endpoint_id: &str, transport: &str) -> Self {
        Self {
            device_id,
            peer_endpoint_id: peer_endpoint_id.to_string(),
            transport: transport.to_string(),
        }
    }
}

/// A signed presence attestation: "this paired device verified its
/// Twin owner locally at this time".
///
/// What travels between devices is only this struct. It contains no
/// biometric data of any kind — no face templates, no voiceprints, no
/// samples. The receiving device trusts it because it trusts the
/// paired device that signed it, not because it saw a face or heard
/// a voice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attestation {
    /// The Twin that issued the attestation. Must equal `owner`.
    pub attester: TwinId,
    /// The Twin whose owner was verified locally. Must equal `attester`.
    pub owner: TwinId,
    /// Unix seconds when the attestation was issued.
    pub issued_at: u64,
    /// Unix seconds after which the attestation must not be accepted.
    pub expires_at: u64,
    /// Plain method label, e.g. `"os-biometric"`. Never biometric data.
    pub method: String,
    /// The attesting device, as recorded in the paired-device list.
    pub device_id: DeviceId,
    /// Transport-level endpoint id observed for the attesting device.
    pub peer_endpoint_id: String,
    /// Transport label, e.g. `"iroh"` or `"mdns-lan"`.
    pub transport: String,
    /// Ed25519 signature by the attester Twin over all fields above.
    pub signature: Vec<u8>,
}

impl Attestation {
    fn payload(&self) -> Vec<u8> {
        payload_bytes(
            &self.attester,
            &self.owner,
            self.issued_at,
            self.expires_at,
            &self.method,
            &self.device_id,
            &self.peer_endpoint_id,
            &self.transport,
        )
    }
}

/// Issue a presence attestation for the Twin's own owner.
///
/// `identity` is the attesting Twin. `owner` must be that Twin's own
/// id — a device vouches only for its own owner, so issuing for any
/// other Twin is refused with [`AttestationError::WrongOwner`].
///
/// `check` is the caller-supplied proof that the local owner check
/// passed (produced by the OS-biometric gate). It must be fresh:
/// verified no more than [`MAX_CHECK_AGE_SECS`] before `issued_at`,
/// and not in the future. `validity_secs` must be between 1 and
/// [`MAX_VALIDITY_SECS`].
pub fn issue_attestation(
    identity: &TwinIdentity,
    owner: &TwinId,
    check: &LocalOwnerCheck,
    proximity: &Proximity,
    issued_at: u64,
    validity_secs: u64,
) -> Result<Attestation, AttestationError> {
    // A device vouches only for its own owner.
    if owner != &identity.twin_id() {
        return Err(AttestationError::WrongOwner);
    }
    if !KNOWN_METHODS.contains(&check.method.as_str()) {
        return Err(AttestationError::MethodUnknown);
    }
    if check.verified_at > issued_at || issued_at - check.verified_at > MAX_CHECK_AGE_SECS {
        return Err(AttestationError::StaleOwnerCheck);
    }
    if validity_secs == 0 || validity_secs > MAX_VALIDITY_SECS {
        return Err(AttestationError::InvalidValidity);
    }
    if proximity.transport.trim().is_empty() {
        return Err(AttestationError::InvalidTransport);
    }
    let expires_at = issued_at + validity_secs;
    let attester = identity.twin_id();
    let signature = identity.sign_bytes(&payload_bytes(
        &attester,
        owner,
        issued_at,
        expires_at,
        &check.method,
        &proximity.device_id,
        &proximity.peer_endpoint_id,
        &proximity.transport,
    ));
    Ok(Attestation {
        attester,
        owner: owner.clone(),
        issued_at,
        expires_at,
        method: check.method.clone(),
        device_id: proximity.device_id.clone(),
        peer_endpoint_id: proximity.peer_endpoint_id.clone(),
        transport: proximity.transport.clone(),
        signature,
    })
}

/// Verify a received presence attestation.
///
/// `paired_devices` is the verifier's own paired-device list, taken
/// from its signed manifest — the attesting device must be in it with
/// a trust level other than `Untrusted`. `revoked_twin_ids` is the
/// already-resolved set of revoked Twin ids, supplied by the
/// revocation module. `now_secs` is the verifier's current Unix time
/// (passed in so verification is deterministic and testable).
///
/// Checks, in order: the method label is recognised; the attestation
/// is for the attester's own Twin; the attester is not revoked; the
/// attesting device is paired; the attestation is within its validity
/// window; the signature verifies against the attester's public key
/// (recovered from the attester Twin id, which is the hex of that key).
///
/// Returns `Ok(())` only when every check passes. On failure returns
/// the precise [`AttestationError`], never a bare bool.
pub fn verify_attestation(
    attestation: &Attestation,
    paired_devices: &[PairedDevice],
    revoked_twin_ids: &[TwinId],
    now_secs: u64,
) -> Result<(), AttestationError> {
    if !KNOWN_METHODS.contains(&attestation.method.as_str()) {
        return Err(AttestationError::MethodUnknown);
    }
    // A device vouches only for its own owner.
    if attestation.owner != attestation.attester {
        return Err(AttestationError::WrongOwner);
    }
    if revoked_twin_ids.contains(&attestation.attester) {
        return Err(AttestationError::Revoked);
    }
    let paired = paired_devices
        .iter()
        .any(|d| d.device_id == attestation.device_id && d.trust != TrustLevel::Untrusted);
    if !paired {
        return Err(AttestationError::NotPaired);
    }
    if now_secs > attestation.expires_at {
        return Err(AttestationError::Expired);
    }
    if attestation.issued_at > now_secs + MAX_CLOCK_SKEW_SECS {
        return Err(AttestationError::NotYetValid);
    }
    let id_bytes = unhex(&attestation.attester.0).map_err(|_| AttestationError::BadKey)?;
    let public_key: [u8; 32] = id_bytes.try_into().map_err(|_| AttestationError::BadKey)?;
    let vk = VerifyingKey::from_bytes(&public_key).map_err(|_| AttestationError::BadKey)?;
    let sig_bytes: [u8; 64] = attestation
        .signature
        .as_slice()
        .try_into()
        .map_err(|_| AttestationError::BadSignature)?;
    let sig = Signature::from_bytes(&sig_bytes);
    vk.verify(&attestation.payload(), &sig)
        .map_err(|_| AttestationError::BadSignature)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixed "now" so tests are deterministic: 2026-12-07 12:00:00 UTC.
    const NOW: u64 = 1_796_000_000;

    fn twin_a() -> TwinIdentity {
        TwinIdentity::generate()
    }

    fn paired_list() -> Vec<PairedDevice> {
        vec![PairedDevice::new(
            DeviceId("device-a".into()),
            TrustLevel::Paired,
            "Twin A device",
        )]
    }

    fn proximity() -> Proximity {
        Proximity::new(DeviceId("device-a".into()), "endpoint-a", "iroh")
    }

    fn fresh_check() -> LocalOwnerCheck {
        LocalOwnerCheck::new("os-biometric", NOW)
    }

    fn good_attestation() -> (TwinIdentity, Attestation) {
        let twin = twin_a();
        let att = issue_attestation(
            &twin,
            &twin.twin_id(),
            &fresh_check(),
            &proximity(),
            NOW,
            300,
        )
        .unwrap();
        (twin, att)
    }

    /// Build an attestation by hand and sign it directly, so tests can
    /// exercise the verifier on inputs `issue_attestation` would never
    /// produce (e.g. an unknown method label, or an owner that is not
    /// the attester).
    #[allow(clippy::too_many_arguments)]
    fn hand_signed(
        signer: &TwinIdentity,
        attester: TwinId,
        owner: TwinId,
        issued_at: u64,
        expires_at: u64,
        method: &str,
        device_id: DeviceId,
        peer_endpoint_id: &str,
        transport: &str,
    ) -> Attestation {
        let signature = signer.sign_bytes(&payload_bytes(
            &attester,
            &owner,
            issued_at,
            expires_at,
            method,
            &device_id,
            peer_endpoint_id,
            transport,
        ));
        Attestation {
            attester,
            owner,
            issued_at,
            expires_at,
            method: method.to_string(),
            device_id,
            peer_endpoint_id: peer_endpoint_id.to_string(),
            transport: transport.to_string(),
            signature,
        }
    }

    #[test]
    fn issue_verify_round_trip() {
        let (twin, att) = good_attestation();
        assert_eq!(att.attester, twin.twin_id());
        assert_eq!(att.owner, twin.twin_id());
        assert_eq!(att.expires_at, NOW + 300);
        assert_eq!(att.method, "os-biometric");
        assert!(verify_attestation(&att, &paired_list(), &[], NOW).is_ok());
    }

    #[test]
    fn issue_for_another_owners_twin_refused() {
        let twin_a = twin_a();
        let twin_b = TwinIdentity::generate();
        let err = issue_attestation(
            &twin_a,
            &twin_b.twin_id(),
            &fresh_check(),
            &proximity(),
            NOW,
            300,
        )
        .unwrap_err();
        assert_eq!(err, AttestationError::WrongOwner);
    }

    #[test]
    fn expired_attestation_rejected() {
        let (_twin, att) = good_attestation();
        // 300s validity: expired one second after the window ends.
        let err = verify_attestation(&att, &paired_list(), &[], NOW + 301).unwrap_err();
        assert_eq!(err, AttestationError::Expired);
    }

    #[test]
    fn unattested_unpaired_device_rejected() {
        let (_twin, att) = good_attestation();
        // Empty paired list: the attesting device is unknown to us.
        let err = verify_attestation(&att, &[], &[], NOW).unwrap_err();
        assert_eq!(err, AttestationError::NotPaired);
        // And a paired list that names a different device.
        let other = vec![PairedDevice::new(
            DeviceId("someone-elses-device".into()),
            TrustLevel::Paired,
            "Twin B device",
        )];
        let err = verify_attestation(&att, &other, &[], NOW).unwrap_err();
        assert_eq!(err, AttestationError::NotPaired);
    }

    #[test]
    fn untrusted_paired_entry_does_not_count() {
        let (_twin, att) = good_attestation();
        let untrusted = vec![PairedDevice::new(
            DeviceId("device-a".into()),
            TrustLevel::Untrusted,
            "Twin A device",
        )];
        let err = verify_attestation(&att, &untrusted, &[], NOW).unwrap_err();
        assert_eq!(err, AttestationError::NotPaired);
    }

    #[test]
    fn revoked_attester_rejected() {
        let (twin, att) = good_attestation();
        let revoked = vec![twin.twin_id()];
        let err = verify_attestation(&att, &paired_list(), &revoked, NOW).unwrap_err();
        assert_eq!(err, AttestationError::Revoked);
    }

    #[test]
    fn tampered_signature_rejected() {
        let (_twin, mut att) = good_attestation();
        att.signature[0] ^= 0xff;
        let err = verify_attestation(&att, &paired_list(), &[], NOW).unwrap_err();
        assert_eq!(err, AttestationError::BadSignature);
    }

    #[test]
    fn tampered_field_rejected() {
        let (_twin, mut att) = good_attestation();
        // Extend the expiry after signing: the signature no longer
        // covers the payload.
        att.expires_at = NOW + 10_000;
        let err = verify_attestation(&att, &paired_list(), &[], NOW).unwrap_err();
        assert_eq!(err, AttestationError::BadSignature);
    }

    #[test]
    fn method_label_validated() {
        // Empty method refused at issue.
        let twin = twin_a();
        let err = issue_attestation(
            &twin,
            &twin.twin_id(),
            &LocalOwnerCheck::new("", NOW),
            &proximity(),
            NOW,
            300,
        )
        .unwrap_err();
        assert_eq!(err, AttestationError::MethodUnknown);

        // Unknown method refused at issue too.
        let err = issue_attestation(
            &twin,
            &twin.twin_id(),
            &LocalOwnerCheck::new("retina-scan-v9", NOW),
            &proximity(),
            NOW,
            300,
        )
        .unwrap_err();
        assert_eq!(err, AttestationError::MethodUnknown);

        // ...and rejected at verify even if it arrives correctly signed.
        let att = hand_signed(
            &twin,
            twin.twin_id(),
            twin.twin_id(),
            NOW,
            NOW + 300,
            "retina-scan-v9",
            DeviceId("device-a".into()),
            "endpoint-a",
            "iroh",
        );
        let err = verify_attestation(&att, &paired_list(), &[], NOW).unwrap_err();
        assert_eq!(err, AttestationError::MethodUnknown);
    }

    #[test]
    fn attestation_for_a_different_owner_rejected_at_verify() {
        let twin_a = twin_a();
        let twin_b = TwinIdentity::generate();
        // Signed by Twin A, but claiming to vouch for Twin B's owner.
        let att = hand_signed(
            &twin_a,
            twin_a.twin_id(),
            twin_b.twin_id(),
            NOW,
            NOW + 300,
            "os-biometric",
            DeviceId("device-a".into()),
            "endpoint-a",
            "iroh",
        );
        let err = verify_attestation(&att, &paired_list(), &[], NOW).unwrap_err();
        assert_eq!(err, AttestationError::WrongOwner);
    }

    #[test]
    fn stale_owner_check_refused_at_issue() {
        let twin = twin_a();
        // Owner check passed more than MAX_CHECK_AGE_SECS ago.
        let stale = LocalOwnerCheck::new("os-biometric", NOW - MAX_CHECK_AGE_SECS - 1);
        let err =
            issue_attestation(&twin, &twin.twin_id(), &stale, &proximity(), NOW, 300).unwrap_err();
        assert_eq!(err, AttestationError::StaleOwnerCheck);
        // And a check claiming a future verification time.
        let future = LocalOwnerCheck::new("os-biometric", NOW + 10);
        let err =
            issue_attestation(&twin, &twin.twin_id(), &future, &proximity(), NOW, 300).unwrap_err();
        assert_eq!(err, AttestationError::StaleOwnerCheck);
    }

    #[test]
    fn validity_bounds_enforced_at_issue() {
        let twin = twin_a();
        let err = issue_attestation(&twin, &twin.twin_id(), &fresh_check(), &proximity(), NOW, 0)
            .unwrap_err();
        assert_eq!(err, AttestationError::InvalidValidity);
        let err = issue_attestation(
            &twin,
            &twin.twin_id(),
            &fresh_check(),
            &proximity(),
            NOW,
            MAX_VALIDITY_SECS + 1,
        )
        .unwrap_err();
        assert_eq!(err, AttestationError::InvalidValidity);
    }

    #[test]
    fn issued_in_the_future_rejected() {
        let (_twin, att) = good_attestation();
        // Verified well before the attestation claims to be issued.
        let err = verify_attestation(&att, &paired_list(), &[], NOW - MAX_CLOCK_SKEW_SECS - 1)
            .unwrap_err();
        assert_eq!(err, AttestationError::NotYetValid);
    }
}
