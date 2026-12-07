//! Twin private keys in the OS keychain, with an encrypted-file fallback.
//!
//! GitHub issue #1: the Twin private key and recovery key used to live in
//! plain JSON on disk. This module moves them into the platform credential
//! store via the `keyring` crate (Apache-2.0, keyring 4.x `v1` feature):
//!
//! - macOS: Keychain Services
//! - Windows: Windows Credential Manager
//! - Linux: Secret Service (gnome-keyring, KWallet, …) over D-Bus
//!
//! Keys are stored as binary secrets (`Entry::set_secret` /
//! `Entry::get_secret`), never as text, and key material is never logged
//! or printed. Each key is one entry, identified by `(service, user)`
//! where `user` is `"<twin-id>:signing"` or `"<twin-id>:recovery"`.
//!
//! # Headless Linux / no Secret Service
//!
//! On a machine with no Secret Service running (no D-Bus session bus,
//! no gnome-keyring/KWallet), the platform store is unavailable and
//! `detect_backend()` returns [`StorageBackend::EncryptedFile`]. The
//! fallback reuses [`EncryptedTwinExport`] from `export.rs` — Argon2id +
//! XChaCha20-Poly1305 over a whole [`TwinExport`] — and does not
//! reimplement any encryption. The fallback file holds *both* keys plus
//! the manifest, so its API works on a whole `TwinExport`, while the
//! keychain API works per key. Callers must supply the passphrase; it is
//! never stored alongside the file.
//!
//! The fallback is weaker than the keychain (its security is only as
//! good as the passphrase), and that is stated on purpose. It exists so
//! a headless machine can still hold Twin keys encrypted at rest instead
//! of in plain JSON.
//!
//! # What this does not do
//!
//! - No secure-enclave storage yet: the keychain stores the raw 32-byte
//!   Ed25519 private key, and loading it puts it in memory. Biometric
//!   gating exists only as the [`BiometricGate`] trait plus the
//!   [`NoBiometrics`] stub in this file — see that section for the real
//!   per-platform OS paths and why they are UNPROVEN here.
//! - No migration of keys already in plain JSON: use
//!   [`EncryptedTwinExport`] / `TwinExport::to_json` for that, then
//!   delete the plain file.
//! - Nothing here ever prints or logs key bytes. Errors carry no key
//!   material. This crate never creates, stores, or matches facial
//!   recognition templates: biometrics are the OS's job, not ours.

use std::path::Path;

use keyring::Entry;
use thiserror::Error;

use crate::export::{EncryptedTwinExport, ExportError};
use crate::identity::TwinId;
use crate::manifest::TwinExport;

/// Which store actually holds the Twin keys on this machine.
///
/// Explicit on purpose: callers — and tests — can see whether keys went
/// to the OS keychain or to the encrypted-file fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageBackend {
    /// The platform credential store (macOS Keychain, Windows Credential
    /// Manager, Linux Secret Service).
    Keychain,
    /// An [`EncryptedTwinExport`] JSON file on disk, protected by a
    /// passphrase. Used when no platform store is available.
    EncryptedFile,
}

#[derive(Debug, Error)]
pub enum KeychainError {
    /// No key is stored for this Twin (never stored, or deleted).
    #[error("no key stored for this twin")]
    NotFound,
    /// The platform credential store is unavailable on this machine
    /// (for example, no Secret Service on headless Linux).
    #[error("the OS keychain is unavailable on this machine")]
    Unavailable,
    /// The platform credential store rejected the operation.
    #[error("the OS keychain operation failed")]
    StoreFailed,
    /// A stored secret did not have the expected length for a key.
    #[error("stored key has the wrong length")]
    BadLength,
    /// Biometric unlock is not available on this machine: no biometric
    /// hardware, nothing enrolled, or no OS biometric API linked.
    /// The key was not released.
    #[error("biometric unlock is unavailable on this machine")]
    BiometricsUnavailable,
    /// A biometric check was attempted and did not pass (failed,
    /// cancelled, or locked out). The key was not released.
    #[error("the biometric check did not pass; the key was not released")]
    BiometricCheckFailed,
    /// The encrypted-file fallback could not encrypt/decrypt.
    /// Carries no key material.
    #[error("encrypted-file fallback failed")]
    FileFallback(#[from] ExportError),
    /// Reading or writing the fallback file failed.
    #[error("reading or writing the fallback file failed")]
    Io(#[from] std::io::Error),
}

fn map_keyring_error(err: keyring::Error) -> KeychainError {
    match err {
        keyring::Error::NoEntry => KeychainError::NotFound,
        keyring::Error::NoDefaultStore
        | keyring::Error::PlatformFailure(_)
        | keyring::Error::NoStorageAccess(_) => KeychainError::Unavailable,
        _ => KeychainError::StoreFailed,
    }
}

/// Is the platform credential store usable on this machine?
///
/// This initialises the store once (the same check `Entry::new` does)
/// and reports the result. `false` on headless Linux with no Secret
/// Service, and on any platform whose store cannot be reached.
pub fn keychain_available() -> bool {
    Entry::store_status().is_ok()
}

/// Which backend should hold Twin keys on this machine?
///
/// [`StorageBackend::Keychain`] when the platform store is available,
/// [`StorageBackend::EncryptedFile`] otherwise. Callers that need the
/// file fallback must then use [`store_twin_keys_file`] /
/// [`load_twin_keys_file`] with a path and passphrase of their own
/// choosing — this function picks the backend, it does not pick a file.
pub fn detect_backend() -> StorageBackend {
    if keychain_available() {
        StorageBackend::Keychain
    } else {
        StorageBackend::EncryptedFile
    }
}

fn signing_user(twin_id: &TwinId) -> String {
    format!("{}:signing", twin_id.0)
}

fn recovery_user(twin_id: &TwinId) -> String {
    format!("{}:recovery", twin_id.0)
}

fn store_secret(service: &str, user: &str, key: &[u8; 32]) -> Result<(), KeychainError> {
    let entry = Entry::new(service, user).map_err(map_keyring_error)?;
    entry.set_secret(key).map_err(map_keyring_error)
}

fn load_secret(service: &str, user: &str) -> Result<[u8; 32], KeychainError> {
    let entry = Entry::new(service, user).map_err(map_keyring_error)?;
    let bytes = entry.get_secret().map_err(map_keyring_error)?;
    bytes.try_into().map_err(|_| KeychainError::BadLength)
}

fn delete_secret(service: &str, user: &str) -> Result<(), KeychainError> {
    let entry = Entry::new(service, user).map_err(map_keyring_error)?;
    match entry.delete_credential() {
        // Deleting a key that is already gone is not an error.
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(map_keyring_error(err)),
    }
}

/// Store a Twin's day-to-day signing private key in the OS keychain.
///
/// `service` groups entries for one application (for example
/// `"acm-twin"`); `twin_id` scopes the entry to one Twin. The key is
/// stored as bytes and is never logged.
pub fn store_twin_key(
    service: &str,
    twin_id: &TwinId,
    private_key: &[u8; 32],
) -> Result<(), KeychainError> {
    store_secret(service, &signing_user(twin_id), private_key)
}

/// Load a Twin's signing private key from the OS keychain.
///
/// Returns [`KeychainError::NotFound`] when no key was stored for this
/// Twin — including when the `twin_id` is simply wrong.
pub fn load_twin_key(service: &str, twin_id: &TwinId) -> Result<[u8; 32], KeychainError> {
    load_secret(service, &signing_user(twin_id))
}

/// Delete a Twin's signing private key from the OS keychain.
///
/// Deleting a key that is not there succeeds.
pub fn delete_twin_key(service: &str, twin_id: &TwinId) -> Result<(), KeychainError> {
    delete_secret(service, &signing_user(twin_id))
}

/// Store a Twin's recovery private key in the OS keychain.
///
/// The recovery key never signs ordinary work; keeping it under a
/// separate entry from the signing key means a caller can hold, load,
/// or delete one without touching the other.
pub fn store_recovery_key(
    service: &str,
    twin_id: &TwinId,
    private_key: &[u8; 32],
) -> Result<(), KeychainError> {
    store_secret(service, &recovery_user(twin_id), private_key)
}

/// Load a Twin's recovery private key from the OS keychain.
pub fn load_recovery_key(service: &str, twin_id: &TwinId) -> Result<[u8; 32], KeychainError> {
    load_secret(service, &recovery_user(twin_id))
}

/// Delete a Twin's recovery private key from the OS keychain.
///
/// Deleting a key that is not there succeeds.
pub fn delete_recovery_key(service: &str, twin_id: &TwinId) -> Result<(), KeychainError> {
    delete_secret(service, &recovery_user(twin_id))
}

/// Encrypted-file fallback: store both Twin keys (and the manifest) in
/// one [`EncryptedTwinExport`] JSON file.
///
/// This is the fallback for machines where [`detect_backend()`] returns
/// [`StorageBackend::EncryptedFile`]. It reuses `export.rs` — Argon2id
/// + XChaCha20-Poly1305 — and writes only the encrypted JSON to `path`.
///
/// The passphrase is the caller's to keep; a wrong passphrase fails
/// decryption on load, it does not produce a garbled Twin.
pub fn store_twin_keys_file(
    path: &Path,
    passphrase: &str,
    export: &TwinExport,
) -> Result<(), KeychainError> {
    let encrypted = EncryptedTwinExport::encrypt(export, passphrase)?;
    let json = encrypted.to_json()?;
    std::fs::write(path, json)?;
    Ok(())
}

/// Encrypted-file fallback: load both Twin keys (and the manifest) back
/// from an [`EncryptedTwinExport`] JSON file.
///
/// Fails with [`KeychainError::Io`] when the file is missing,
/// [`KeychainError::FileFallback`] when the passphrase is wrong or the
/// file was tampered with.
pub fn load_twin_keys_file(path: &Path, passphrase: &str) -> Result<TwinExport, KeychainError> {
    let json = std::fs::read_to_string(path)?;
    let encrypted = EncryptedTwinExport::from_json(&json)?;
    let export = encrypted.decrypt(passphrase)?;
    Ok(export)
}

// ── Biometric-gated unlock ──────────────────────────────────────────
//
// HARD CONSTRAINT, stated once and enforced by what is *not* in this
// file: this app NEVER creates, stores, or matches facial recognition
// templates. There is no face-detection or face-matching code or
// dependency here, no face embeddings, no face templates in the repo
// or on disk. Biometric matching is done entirely by the operating
// system; the app only ever receives a yes/no — and, on the strong
// per-platform paths below, the OS only releases the stored secret
// after the check passes.
//
// # The interface
//
// [`BiometricGate`] is the gating interface. A real implementation
// asks the OS to run its biometric prompt and returns the Twin key
// only when the OS releases it. Gating is opt-in: the plain
// `store_*` / `load_*` functions above keep working without any
// gate, and a caller that never constructs a gate never prompts.
//
// # What is real here, and what is a stub
//
// In this build the only implementation is [`NoBiometrics`], which
// always returns [`KeychainError::BiometricsUnavailable`]. This Linux
// sandbox has no biometric hardware and no Windows Hello / Touch ID /
// Face ID, so nothing here is proven on real hardware — the trait,
// the stub, and the tests below are UNPROVEN on real hardware until
// a platform implementation is built and run on a real device.
//
// # The real per-platform paths (documented, not implemented here)
//
// macOS / iOS — the keyring ecosystem already has a biometric path:
// the `apple-native-keyring-store` crate, `protected` module, with
// `AccessPolicy::RequireUserPresence` ("each access requires biometry
// or the device passcode"), selected per entry with the
// `access-policy = "require-user-presence"` modifier via keyring-core
// `Entry::new_with_modifiers`. That is the path a real macOS/iOS
// `BiometricGate` should use: the secret is stored under the
// biometric access policy, so the OS itself refuses to release it
// until Face ID / Touch ID passes. Requirements, verified against
// the crate docs: code-signed app with a provisioning profile,
// macOS 10.15 or later; command-line tools cannot use it. The raw
// Security-framework equivalent is
// `SecAccessControlCreateWithFlags` with the `.biometryCurrentSet`
// flag plus `kSecAttrAccessControl` on the keychain item, with
// availability checked via
// `LAContext.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics)`.
//
// Windows — `Windows.Security.Credentials.UI.UserConsentVerifier`:
// `CheckAvailabilityAsync` to probe, `RequestVerificationAsync` to
// prompt (UWP), or `UserConsentVerifierInterop
// .RequestVerificationForWindowAsync` for desktop apps, which needs
// the window handle. The strong form is TPM-backed:
// `KeyCredentialManager` (`IsSupportedAsync`, `RequestCreateAsync`,
// `OpenAsync`, `KeyCredential.RequestSignAsync`): the private key
// never leaves the TPM and Windows Hello releases it per use.
//
// SECURITY WARNING, verified from the platform docs: a bare boolean
// gate — `LAContext.evaluatePolicy` / `UserConsentVerifier` returning
// "verified" and then reading a normally-stored key — is only a
// client-side check. On Apple it is classified CWE-288 (OWASP MASTG
// fails apps that rely on it alone); on Windows the same pattern is
// bypassable by a local attacker. A real `BiometricGate` must bind
// the secret to the biometric in the OS (Apple access-control item /
// Windows TPM key), so there is no alternate path that skips the
// check. The trait is shaped for that: implementations return the
// key only as the OS releases it, they do not check-then-read.
//
// Linux — there is no standard biometric-gated secret store. The
// Secret Service (gnome-keyring / KWallet) has no biometric binding,
// and fprintd is not wired to the keychain. On Linux the honest
// answer is [`NoBiometrics`] plus the encrypted-file fallback, or a
// passphrase, until a platform story exists.
//
// Sources for the API names above: docs.rs `keyring` (v1 module),
// docs.rs `apple-native-keyring-store` (`protected` module,
// `AccessPolicy`), Microsoft Learn `UserConsentVerifier` and
// Windows Hello docs. The umbrella `keyring` crate used by this
// module exposes NO biometric-gating API at all — its macOS backend
// is the legacy login Keychain, not biometric-gated by default.

/// OS biometric gate for Twin keys.
///
/// A real implementation asks the operating system to run its
/// biometric prompt (Windows Hello face/fingerprint, macOS Touch ID /
/// Face ID) and returns the Twin key only when the OS releases it.
/// The OS does the biometric matching; this app never sees a face,
/// a fingerprint, or any biometric template.
///
/// Gating is opt-in: nothing in this module consults a gate unless
/// the caller explicitly calls one of these methods.
pub trait BiometricGate {
    /// Can this gate actually prompt for biometrics on this machine,
    /// right now? `false` means: don't prompt, don't pretend — use
    /// the plain keychain path or the encrypted-file fallback instead.
    fn biometrics_available(&self) -> bool;

    /// Run the OS biometric check and, only if it passes, return the
    /// Twin's day-to-day signing private key.
    ///
    /// Fails with [`KeychainError::BiometricsUnavailable`] when this
    /// machine cannot do biometrics, [`KeychainError::BiometricCheckFailed`]
    /// when the check was attempted and did not pass, and
    /// [`KeychainError::NotFound`] when no key is stored for this Twin.
    fn unlock_twin_key(&self, service: &str, twin_id: &TwinId) -> Result<[u8; 32], KeychainError>;

    /// Run the OS biometric check and, only if it passes, return the
    /// Twin's recovery private key.
    fn unlock_recovery_key(
        &self,
        service: &str,
        twin_id: &TwinId,
    ) -> Result<[u8; 32], KeychainError>;
}

/// The biometric gate for machines with no biometrics.
///
/// Always reports unavailable and never returns a key — not a panic,
/// not a silent success. This is the only implementation in this
/// build: this Linux sandbox has no biometric hardware and no
/// Windows Hello / Touch ID / Face ID. UNPROVEN on real hardware
/// until a platform implementation is built and run on a real device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoBiometrics;

impl BiometricGate for NoBiometrics {
    fn biometrics_available(&self) -> bool {
        false
    }

    fn unlock_twin_key(
        &self,
        _service: &str,
        _twin_id: &TwinId,
    ) -> Result<[u8; 32], KeychainError> {
        Err(KeychainError::BiometricsUnavailable)
    }

    fn unlock_recovery_key(
        &self,
        _service: &str,
        _twin_id: &TwinId,
    ) -> Result<[u8; 32], KeychainError> {
        Err(KeychainError::BiometricsUnavailable)
    }
}

/// Is OS biometric unlock available on this machine, right now?
///
/// In this build this always returns `false`: the only gate linked
/// is [`NoBiometrics`], and no platform biometric API is called. On
/// a real Windows/macOS build this must query the OS instead —
/// `UserConsentVerifier.CheckAvailabilityAsync` on Windows,
/// `LAContext.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics)`
/// on Apple platforms — and must not be faked to `true`.
pub fn biometrics_available() -> bool {
    NoBiometrics.biometrics_available()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::TwinIdentity;
    use crate::manifest::TwinProfile;
    use crate::{PairedDevice, TwinContext};
    use acm_core::{DeviceId, TrustLevel};

    const SERVICE: &str = "acm-twin-test";

    fn sample_export() -> TwinExport {
        let twin = TwinIdentity::generate();
        let mut ctx = TwinContext::new();
        ctx.set("pref.tone", "warm");
        let manifest = twin
            .sign_manifest(
                TwinProfile::new("Alex"),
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

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("acm-twin-keychain-test-{name}.json"))
    }

    fn remove_quietly(path: &Path) {
        let _ = std::fs::remove_file(path);
    }

    /// Skip the keychain round-trip test cleanly when no platform
    /// store is available (headless Linux), instead of failing it.
    /// Returns true when the test body should run.
    fn keychain_present_or_skip() -> bool {
        if keychain_available() {
            true
        } else {
            eprintln!("SKIP: no OS keychain available on this machine (headless Linux?)");
            false
        }
    }

    #[test]
    fn detect_backend_matches_store_status() {
        // detect_backend() must agree with the raw store check, on any
        // machine: Keychain exactly when the store initialises.
        let expected = if keychain_available() {
            StorageBackend::Keychain
        } else {
            StorageBackend::EncryptedFile
        };
        assert_eq!(detect_backend(), expected);
    }

    #[test]
    fn keychain_signing_key_roundtrip() {
        if !keychain_present_or_skip() {
            return;
        }
        let twin = TwinIdentity::generate();
        let id = twin.twin_id();
        let key = twin.signing_private_key_bytes();
        store_twin_key(SERVICE, &id, &key).unwrap();
        let loaded = load_twin_key(SERVICE, &id).unwrap();
        assert_eq!(loaded, key);
        delete_twin_key(SERVICE, &id).unwrap();
        assert!(matches!(
            load_twin_key(SERVICE, &id),
            Err(KeychainError::NotFound)
        ));
    }

    #[test]
    fn keychain_recovery_key_roundtrip() {
        if !keychain_present_or_skip() {
            return;
        }
        let twin = TwinIdentity::generate();
        let id = twin.twin_id();
        let key = twin.recovery_private_key_bytes();
        store_recovery_key(SERVICE, &id, &key).unwrap();
        let loaded = load_recovery_key(SERVICE, &id).unwrap();
        assert_eq!(loaded, key);
        // Signing and recovery live under separate entries: deleting
        // the recovery key must not disturb the signing key.
        store_twin_key(SERVICE, &id, &twin.signing_private_key_bytes()).unwrap();
        delete_recovery_key(SERVICE, &id).unwrap();
        assert!(matches!(
            load_recovery_key(SERVICE, &id),
            Err(KeychainError::NotFound)
        ));
        assert_eq!(
            load_twin_key(SERVICE, &id).unwrap(),
            twin.signing_private_key_bytes()
        );
        delete_twin_key(SERVICE, &id).unwrap();
    }

    #[test]
    fn keychain_delete_is_idempotent() {
        if !keychain_present_or_skip() {
            return;
        }
        let twin = TwinIdentity::generate();
        let id = twin.twin_id();
        // Never stored: deleting must still succeed.
        delete_twin_key(SERVICE, &id).unwrap();
        delete_recovery_key(SERVICE, &id).unwrap();
    }

    #[test]
    fn keychain_wrong_twin_is_not_found() {
        if !keychain_present_or_skip() {
            return;
        }
        let stored = TwinIdentity::generate();
        let other = TwinIdentity::generate();
        let key = stored.signing_private_key_bytes();
        store_twin_key(SERVICE, &stored.twin_id(), &key).unwrap();
        // A different Twin ID — the "wrong twin" — must not find it,
        // and must not find the other Twin's recovery key either.
        assert!(matches!(
            load_twin_key(SERVICE, &other.twin_id()),
            Err(KeychainError::NotFound)
        ));
        assert!(matches!(
            load_recovery_key(SERVICE, &other.twin_id()),
            Err(KeychainError::NotFound)
        ));
        delete_twin_key(SERVICE, &stored.twin_id()).unwrap();
    }

    #[test]
    fn keychain_unavailable_maps_to_unavailable_not_notfound() {
        // On a machine with no platform store, a load must report the
        // store as unavailable — not "no key stored", which would be a
        // lie. On a machine with a store, this test has nothing to
        // check, so it passes vacuously.
        if keychain_available() {
            return;
        }
        let twin = TwinIdentity::generate();
        let id = twin.twin_id();
        assert!(matches!(
            load_twin_key(SERVICE, &id),
            Err(KeychainError::Unavailable)
        ));
        assert!(matches!(
            store_twin_key(SERVICE, &id, &twin.signing_private_key_bytes()),
            Err(KeychainError::Unavailable)
        ));
    }

    #[test]
    fn file_fallback_roundtrip() {
        let path = temp_path("roundtrip");
        remove_quietly(&path);
        let export = sample_export();
        store_twin_keys_file(&path, "correct horse battery staple", &export).unwrap();
        // The file on disk must be encrypted JSON, never plain keys:
        // it must not contain the twin id in the clear.
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("argon2id"));
        assert!(!on_disk.contains(&export.manifest.twin_id.0));
        let restored = load_twin_keys_file(&path, "correct horse battery staple").unwrap();
        assert_eq!(restored.signing_private_key, export.signing_private_key);
        assert_eq!(restored.recovery_private_key, export.recovery_private_key);
        assert_eq!(restored.manifest.twin_id, export.manifest.twin_id);
        assert!(restored.manifest.verify().is_ok());
        remove_quietly(&path);
    }

    #[test]
    fn file_fallback_missing_file_is_io_error() {
        let path = temp_path("definitely-not-there");
        remove_quietly(&path);
        assert!(matches!(
            load_twin_keys_file(&path, "passphrase"),
            Err(KeychainError::Io(_))
        ));
    }

    #[test]
    fn file_fallback_wrong_passphrase_fails() {
        let path = temp_path("wrong-passphrase");
        remove_quietly(&path);
        let export = sample_export();
        store_twin_keys_file(&path, "right-passphrase", &export).unwrap();
        assert!(matches!(
            load_twin_keys_file(&path, "wrong-passphrase"),
            Err(KeychainError::FileFallback(_))
        ));
        remove_quietly(&path);
    }

    #[test]
    fn file_fallback_corrupted_file_fails() {
        let path = temp_path("corrupted");
        remove_quietly(&path);
        let export = sample_export();
        store_twin_keys_file(&path, "passphrase", &export).unwrap();
        // Corrupt the stored bytes: flip a character deep in the file.
        // A tampered file must fail decryption, never load a garbled Twin.
        let mut on_disk = std::fs::read_to_string(&path).unwrap();
        let mid = on_disk.len() / 2;
        let mut bytes = on_disk.as_bytes().to_vec();
        bytes[mid] ^= 0x01;
        on_disk = String::from_utf8_lossy(&bytes).into_owned();
        std::fs::write(&path, on_disk).unwrap();
        assert!(matches!(
            load_twin_keys_file(&path, "passphrase"),
            Err(KeychainError::FileFallback(_))
        ));
        remove_quietly(&path);
    }

    #[test]
    fn file_fallback_overwrite_replaces_keys() {
        let path = temp_path("overwrite");
        remove_quietly(&path);
        let first = sample_export();
        let second = sample_export();
        store_twin_keys_file(&path, "passphrase", &first).unwrap();
        store_twin_keys_file(&path, "passphrase", &second).unwrap();
        let restored = load_twin_keys_file(&path, "passphrase").unwrap();
        assert_eq!(restored.manifest.twin_id, second.manifest.twin_id);
        assert_ne!(restored.manifest.twin_id, first.manifest.twin_id);
        remove_quietly(&path);
    }

    #[test]
    fn biometric_stub_reports_unavailable_never_a_key() {
        // The stub must fail closed: a distinct BiometricsUnavailable
        // error, not a panic, not a silent success, and never a key.
        let gate = NoBiometrics;
        assert!(!gate.biometrics_available());
        assert!(!biometrics_available());
        let twin = TwinIdentity::generate();
        let id = twin.twin_id();
        assert!(matches!(
            gate.unlock_twin_key(SERVICE, &id),
            Err(KeychainError::BiometricsUnavailable)
        ));
        assert!(matches!(
            gate.unlock_recovery_key(SERVICE, &id),
            Err(KeychainError::BiometricsUnavailable)
        ));
        // Even for a Twin whose keys exist in the plain store, the
        // gate must not hand them out without a biometric check.
        let path = temp_path("stub-must-not-leak");
        remove_quietly(&path);
        let export = sample_export();
        store_twin_keys_file(&path, "passphrase", &export).unwrap();
        assert!(matches!(
            gate.unlock_twin_key(SERVICE, &export.manifest.twin_id),
            Err(KeychainError::BiometricsUnavailable)
        ));
        remove_quietly(&path);
    }

    #[test]
    fn biometric_gate_is_opt_in_plain_paths_need_no_gate() {
        // Gating is opt-in: the plain store/load paths never consult
        // a gate. Exercise that through the file fallback, which
        // works on every machine including this one.
        let path = temp_path("no-gate-needed");
        remove_quietly(&path);
        let export = sample_export();
        store_twin_keys_file(&path, "passphrase", &export).unwrap();
        let restored = load_twin_keys_file(&path, "passphrase").unwrap();
        assert_eq!(restored.signing_private_key, export.signing_private_key);
        assert_eq!(restored.recovery_private_key, export.recovery_private_key);
        remove_quietly(&path);
        // And where a platform keychain exists, the plain keychain
        // path also works with no gate involved.
        if keychain_present_or_skip() {
            let twin = TwinIdentity::generate();
            let id = twin.twin_id();
            store_twin_key(SERVICE, &id, &twin.signing_private_key_bytes()).unwrap();
            assert_eq!(
                load_twin_key(SERVICE, &id).unwrap(),
                twin.signing_private_key_bytes()
            );
            delete_twin_key(SERVICE, &id).unwrap();
        }
    }
}
