//! Twin-signed revocation list, carried as Twin Memory entries.
//!
//! GitHub issue #2: when a device is lost, stolen, or simply no
//! longer trusted, the Twin must be able to say so — and every
//! paired device must honour it by dropping the device from its
//! paired list and refusing its tasks. There is no server and
//! there must not be one, so revocations travel the same way
//! Twin Memory travels: as signed entries in a [`TwinMemoryStore`],
//! merged between devices with the same rules as any other memory.
//!
//! A revocation entry says "device X / key Y is revoked from this
//! date", for a stated reason, signed by the Twin. It reuses the
//! existing Twin Memory signing scheme — the signature on a
//! revocation IS a [`SignedMemoryEntry`] signature, verified by
//! [`SignedMemoryEntry::verify`]. No second signing scheme is
//! invented here. The one shared contract is the payload format
//! string in `memory.rs` (`entry_payload`): it is reproduced
//! verbatim in [`memory_entry_payload`] below, and the two must
//! stay in sync. If `memory.rs` ever changes that format, this
//! module's signatures stop verifying, and the round-trip tests
//! in this file will say so loudly.
//!
//! Revocation is permanent and monotonic:
//! - A revocation entry is never deleted by a merge. Merging an
//!   old (pre-revocation) store into a post-revocation store
//!   leaves the revocation untouched, because
//!   [`TwinMemoryStore::merge`] only touches keys the other store
//!   has — it never deletes a key the other store lacks.
//! - If two revocations for the same device or key are ever seen,
//!   the earliest `revoked_from` wins. A later re-issue cannot
//!   move the revocation date forward, and there is no
//!   "un-revoke": nothing in this module can remove a revocation
//!   from a [`RevocationList`].
//! - The journal keeps history where the live store keeps only
//!   the latest entry per key, so [`RevocationList::collect_from_journal`]
//!   sees every revocation ever recorded, including one a
//!   higher-version re-issue replaced in the live store. Collect
//!   from the journal when monotonicity matters most.
//!
//! Honest limits, stated here so nobody has to discover them:
//! - A revocation entry is stored non-private on purpose: a
//!   private entry is dropped when merging from an untrusted
//!   peer, and a revocation that does not propagate is useless.
//!   Revocations therefore carry no sensitive content — just a
//!   device id and/or key, a date, and a reason.
//! - [`TwinMemoryStore::merge`] replaces a same-key entry with a
//!   higher-version one. A higher-version revocation entry needs
//!   a valid Twin signature, so only the Twin owner (or whoever
//!   holds the Twin key) can re-issue one — but if they do, the
//!   live store keeps only the newer entry. The
//!   earliest-wins rule in [`RevocationList`] then only applies
//!   when both entries are visible to it (two lists merged, or
//!   a journal replay). This module cannot fully guarantee
//!   earliest-wins against a Twin-signed re-issue that replaces
//!   the stored entry, because it does not own `memory.rs`.
//! - A manifest ([`TwinManifest`]) carries no per-device public
//!   key, so [`apply_revocations`] can only prune by device id.
//!   A key-only revocation (no device id) is enforced by
//!   [`refuse_task_from`], the check a task router calls —
//!   not by manifest pruning.
//! - Revocation says nothing about tasks the device already ran,
//!   or data it already holds. It stops future work, it does
//!   not undo the past.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use acm_core::DeviceId;
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::identity::{hex, TwinId, TwinIdentity};
use crate::manifest::PairedDevice;
use crate::memory::{JournalRecord, MemoryError, SignedMemoryEntry, TwinMemoryStore};

/// Memory keys for revocations live under this prefix, so a store
/// can be scanned for them without knowing every device id.
pub const REVOCATION_KEY_PREFIX: &str = "revocation.";

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Errors from revocation.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RevocationError {
    #[error("a revocation needs a device id, a public key, or both")]
    NoSubject,
    #[error("a revocation failed signature verification")]
    BadSignature,
    #[error("a revocation belongs to a different Twin")]
    WrongTwin,
    #[error("the memory entry is not a revocation (key must start with \"revocation.\")")]
    NotARevocation,
    #[error("a revocation entry is malformed: {0}")]
    MalformedEntry(String),
    #[error("twin memory error: {0}")]
    Memory(#[from] MemoryError),
    #[error("device is revoked since {revoked_from}: {reason}")]
    Revoked {
        device_id: Option<DeviceId>,
        public_key_hex: Option<String>,
        revoked_from: u64,
        reason: String,
    },
}

/// The value stored in the Twin Memory entry for a revocation:
/// who is revoked, from when, and why. Serialised as JSON into
/// the memory entry's `value` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RevocationValue {
    #[serde(skip_serializing_if = "Option::is_none")]
    device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    public_key_hex: Option<String>,
    revoked_from: u64,
    reason: String,
}

/// The memory key for a revocation. A device id takes precedence
/// over a key hex when both are given; a revocation with neither
/// has no key and cannot be stored.
pub fn revocation_memory_key(
    device_id: Option<&DeviceId>,
    public_key_hex: Option<&str>,
) -> Option<String> {
    if let Some(id) = device_id {
        Some(format!("{REVOCATION_KEY_PREFIX}device.{}", id.0))
    } else {
        public_key_hex.map(|k| format!("{REVOCATION_KEY_PREFIX}key.{k}"))
    }
}

/// The exact bytes that get signed for a revocation's memory
/// entry. This MUST match `entry_payload` in `memory.rs`
/// character for character:
///
/// `twin-memory-v1|{twin_id}|{key}|{value}|{version}|{device_id}|{private}`
///
/// The signature is therefore a Twin Memory signature, verified
/// by [`SignedMemoryEntry::verify`]. Changing this format
/// invalidates old signatures — which is the point.
fn memory_entry_payload(
    twin_id: &TwinId,
    key: &str,
    value: &str,
    version: u64,
    device_id: &DeviceId,
    private: bool,
) -> Vec<u8> {
    format!(
        "twin-memory-v1|{}|{}|{}|{}|{}|{}",
        twin_id.0, key, value, version, device_id.0, private
    )
    .into_bytes()
}

/// One revocation: a device and/or a public key revoked from a
/// date, for a reason, signed by the Twin.
///
/// The signature is the Twin Memory signature over the entry
/// this revocation becomes in a [`TwinMemoryStore`] — see
/// [`RevocationEntry::to_memory_entry`]. It is bound to the
/// memory key, the JSON value, the version, the issuing device
/// and the privacy flag, so changing any of them after signing
/// breaks verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevocationEntry {
    /// The revoked device, if the revocation names one.
    pub device_id: Option<DeviceId>,
    /// The revoked public key, as lowercase hex, if the
    /// revocation names one.
    pub public_key_hex: Option<String>,
    /// Unix seconds: the device is revoked from this date.
    pub revoked_from: u64,
    /// Why it was revoked, in the owner's words.
    pub reason: String,
    /// The Twin that issued this revocation.
    pub twin_id: TwinId,
    /// The Twin Memory key this revocation is stored under.
    pub memory_key: String,
    /// The Twin Memory version this revocation was signed at.
    pub version: u64,
    /// The device that issued the revocation (the writer of the
    /// memory entry), not the device being revoked.
    pub issuer_device_id: DeviceId,
    /// Revocations are always stored non-private, so they
    /// propagate even to untrusted peers. Kept as a field so
    /// the signature covers it, like any memory entry.
    pub private: bool,
    /// The Twin's signature over the memory-entry payload.
    pub signature: Vec<u8>,
}

impl RevocationEntry {
    fn value_json(
        device_id: Option<&DeviceId>,
        public_key_hex: Option<&str>,
        revoked_from: u64,
        reason: &str,
    ) -> Result<String, RevocationError> {
        let value = RevocationValue {
            device_id: device_id.map(|d| d.0.clone()),
            public_key_hex: public_key_hex.map(str::to_string),
            revoked_from,
            reason: reason.to_string(),
        };
        serde_json::to_string(&value).map_err(|e| RevocationError::MalformedEntry(e.to_string()))
    }

    /// Verify this revocation against the Twin's public key.
    /// Fails if the Twin ID does not match the key, or if the
    /// device, key, date, reason, memory key, version or issuer
    /// was changed after signing.
    pub fn verify(&self, verifying_key: &VerifyingKey) -> Result<(), RevocationError> {
        if self.device_id.is_none() && self.public_key_hex.is_none() {
            return Err(RevocationError::NoSubject);
        }
        // The Twin ID is the hex of the Twin's public key. The
        // entry must claim the Twin whose key is checking it —
        // a revocation from another Twin never verifies here,
        // even if its signature is valid under its own key.
        if self.twin_id.0 != hex(verifying_key.as_bytes()) {
            return Err(RevocationError::WrongTwin);
        }
        self.to_memory_entry()
            .verify(verifying_key)
            .map_err(|_| RevocationError::BadSignature)
    }

    /// The Twin Memory entry this revocation is stored as. The
    /// signature is the one the Twin made at issue time, over
    /// exactly these fields.
    pub fn to_memory_entry(&self) -> SignedMemoryEntry {
        let value = Self::value_json(
            self.device_id.as_ref(),
            self.public_key_hex.as_deref(),
            self.revoked_from,
            &self.reason,
        )
        .expect("a RevocationEntry always serialises to JSON");
        SignedMemoryEntry {
            key: self.memory_key.clone(),
            value,
            version: self.version,
            device_id: self.issuer_device_id.clone(),
            twin_id: self.twin_id.clone(),
            private: self.private,
            signature: self.signature.clone(),
        }
    }

    /// Rebuild a revocation from its Twin Memory entry. This
    /// parses the entry; it does NOT verify the signature —
    /// call [`RevocationEntry::verify`] (or collect through
    /// [`RevocationList::collect_from_store`], which verifies)
    /// before trusting it.
    pub fn from_memory_entry(entry: &SignedMemoryEntry) -> Result<Self, RevocationError> {
        if !entry.key.starts_with(REVOCATION_KEY_PREFIX) {
            return Err(RevocationError::NotARevocation);
        }
        let value: RevocationValue = serde_json::from_str(&entry.value)
            .map_err(|e| RevocationError::MalformedEntry(e.to_string()))?;
        let device_id = value.device_id.map(DeviceId);
        if device_id.is_none() && value.public_key_hex.is_none() {
            return Err(RevocationError::NoSubject);
        }
        Ok(Self {
            device_id,
            public_key_hex: value.public_key_hex,
            revoked_from: value.revoked_from,
            reason: value.reason,
            twin_id: entry.twin_id.clone(),
            memory_key: entry.key.clone(),
            version: entry.version,
            issuer_device_id: entry.device_id.clone(),
            private: entry.private,
            signature: entry.signature.clone(),
        })
    }
}

/// Issue a revocation: the Twin signs "device X / key Y is
/// revoked from `revoked_from`, because `reason`".
///
/// At least one of `device_id` and `public_key_hex` must be
/// given. `issuer_device_id` is the device doing the revoking
/// (the writer of the memory entry). `version` is the Twin
/// Memory version to sign at — use 1 for a first revocation,
/// or one past the version already stored for this memory key
/// (see [`store_revocation`], which works that out for you).
/// The revocation is stored non-private, so it propagates on
/// merge even to untrusted peers.
pub fn issue_revocation(
    identity: &TwinIdentity,
    device_id: Option<&DeviceId>,
    public_key_hex: Option<&str>,
    revoked_from: u64,
    reason: &str,
    issuer_device_id: &DeviceId,
    version: u64,
) -> Result<RevocationEntry, RevocationError> {
    let memory_key =
        revocation_memory_key(device_id, public_key_hex).ok_or(RevocationError::NoSubject)?;
    let twin_id = identity.twin_id();
    let value = RevocationEntry::value_json(device_id, public_key_hex, revoked_from, reason)?;
    let payload = memory_entry_payload(
        &twin_id,
        &memory_key,
        &value,
        version,
        issuer_device_id,
        false,
    );
    let signature = identity.sign_bytes(&payload);
    Ok(RevocationEntry {
        device_id: device_id.cloned(),
        public_key_hex: public_key_hex.map(str::to_string),
        revoked_from,
        reason: reason.to_string(),
        twin_id,
        memory_key,
        version,
        issuer_device_id: issuer_device_id.clone(),
        private: false,
        signature,
    })
}

/// Issue a revocation dated now.
pub fn issue_revocation_now(
    identity: &TwinIdentity,
    device_id: Option<&DeviceId>,
    public_key_hex: Option<&str>,
    reason: &str,
    issuer_device_id: &DeviceId,
    version: u64,
) -> Result<RevocationEntry, RevocationError> {
    issue_revocation(
        identity,
        device_id,
        public_key_hex,
        now_secs(),
        reason,
        issuer_device_id,
        version,
    )
}

/// Verify a revocation against the Twin's public key. See
/// [`RevocationEntry::verify`].
pub fn verify_revocation(
    entry: &RevocationEntry,
    verifying_key: &VerifyingKey,
) -> Result<(), RevocationError> {
    entry.verify(verifying_key)
}

/// Issue a revocation and write it into a [`TwinMemoryStore`]
/// in one step, using the store's own `set` so the entry is
/// signed and journaled exactly like any other memory.
///
/// The version is worked out from what the store already holds
/// for this memory key (one past the stored version, or 1 for
/// a first revocation), so the stored entry and the returned
/// [`RevocationEntry`] always agree. Returns the revocation
/// as stored.
pub fn store_revocation(
    store: &mut TwinMemoryStore,
    identity: &TwinIdentity,
    device_id: Option<&DeviceId>,
    public_key_hex: Option<&str>,
    revoked_from: u64,
    reason: &str,
    issuer_device_id: &DeviceId,
) -> Result<RevocationEntry, RevocationError> {
    let memory_key =
        revocation_memory_key(device_id, public_key_hex).ok_or(RevocationError::NoSubject)?;
    let version = store.get(&memory_key).map(|e| e.version + 1).unwrap_or(1);
    let issued = issue_revocation(
        identity,
        device_id,
        public_key_hex,
        revoked_from,
        reason,
        issuer_device_id,
        version,
    )?;
    let value = RevocationEntry::value_json(device_id, public_key_hex, revoked_from, reason)?;
    let stored = store.set(identity, &memory_key, &value, false, issuer_device_id)?;
    let stored = stored.clone();
    // The store signed the same payload, so the stored entry
    // must be the revocation we just issued.
    debug_assert_eq!(stored.signature, issued.signature);
    RevocationEntry::from_memory_entry(&stored)
}

/// One device dropped by [`apply_revocations`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedDevice {
    pub device_id: DeviceId,
    pub reason: String,
    pub revoked_from: u64,
}

/// What [`apply_revocations`] did. Every drop is reported —
/// nothing in a revocation is silent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevocationReport {
    /// Devices removed from the paired list.
    pub dropped: Vec<DroppedDevice>,
    /// Devices kept.
    pub kept: usize,
}

/// The revocation list a Twin carries: every revocation it
/// knows about, indexed by subject. Revocation is permanent
/// and monotonic — entries are only ever added, and when two
/// revocations name the same device or key, the earliest
/// `revoked_from` wins. There is no remove, and no un-revoke.
#[derive(Debug, Clone, Default)]
pub struct RevocationList {
    /// Subject key -> revocation. A revocation naming both a
    /// device and a key appears under both subject keys.
    entries: BTreeMap<String, RevocationEntry>,
}

fn subject_key_device(device_id: &DeviceId) -> String {
    format!("device:{}", device_id.0)
}

fn subject_key_public_key(public_key_hex: &str) -> String {
    format!("key:{public_key_hex}")
}

impl RevocationList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// All revocations in the list, one per subject key.
    pub fn entries(&self) -> &BTreeMap<String, RevocationEntry> {
        &self.entries
    }

    fn subject_keys(entry: &RevocationEntry) -> Vec<String> {
        let mut keys = Vec::new();
        if let Some(id) = &entry.device_id {
            keys.push(subject_key_device(id));
        }
        if let Some(k) = &entry.public_key_hex {
            keys.push(subject_key_public_key(k));
        }
        keys
    }

    /// Add a revocation. If this subject is already revoked,
    /// the earliest `revoked_from` wins — a later re-issue
    /// cannot move the date forward, and an earlier one (from
    /// a journal replay, or a merge from a device that saw it
    /// first) replaces a later one. Returns true if the list
    /// changed.
    pub fn insert(&mut self, entry: RevocationEntry) -> bool {
        let mut changed = false;
        for key in Self::subject_keys(&entry) {
            match self.entries.get(&key) {
                None => {
                    self.entries.insert(key, entry.clone());
                    changed = true;
                }
                Some(existing) if entry.revoked_from < existing.revoked_from => {
                    self.entries.insert(key, entry.clone());
                    changed = true;
                }
                _ => {}
            }
        }
        changed
    }

    /// Merge another list into this one. Revocations are only
    /// ever added, never dropped, and the earliest
    /// `revoked_from` per subject wins. Merging an old list
    /// (from before a revocation) into a new one changes
    /// nothing; merging a new list into an old one propagates
    /// every revocation.
    pub fn merge(&mut self, other: &RevocationList) {
        // One entry can sit under two subject keys, so
        // de-duplicate by memory key before inserting.
        let mut seen: Vec<&RevocationEntry> = Vec::new();
        for entry in other.entries.values() {
            if !seen.iter().any(|e| e.memory_key == entry.memory_key) {
                seen.push(entry);
            }
        }
        for entry in seen {
            self.insert(entry.clone());
        }
    }

    /// The revocation for a device, if it is revoked.
    pub fn get_for_device(&self, device_id: &DeviceId) -> Option<&RevocationEntry> {
        self.entries.get(&subject_key_device(device_id))
    }

    /// The revocation for a public key, if it is revoked.
    pub fn get_for_key(&self, public_key_hex: &str) -> Option<&RevocationEntry> {
        self.entries.get(&subject_key_public_key(public_key_hex))
    }

    /// Is this device revoked?
    pub fn is_revoked_device(&self, device_id: &DeviceId) -> bool {
        self.get_for_device(device_id).is_some()
    }

    /// Is this public key revoked?
    pub fn is_revoked_key(&self, public_key_hex: &str) -> bool {
        self.get_for_key(public_key_hex).is_some()
    }

    /// Is this device revoked, or is the key it presents revoked?
    pub fn is_revoked(&self, device_id: &DeviceId, public_key_hex: Option<&str>) -> bool {
        self.is_revoked_device(device_id)
            || public_key_hex
                .map(|k| self.is_revoked_key(k))
                .unwrap_or(false)
    }

    /// Build a list from a [`TwinMemoryStore`]: scan for
    /// `revocation.*` entries, verify each signature against
    /// the Twin's key, and keep the earliest revocation per
    /// subject. Returns the list and the memory keys that were
    /// rejected (bad signature, wrong Twin, or malformed) —
    /// rejected entries are never applied.
    ///
    /// Note: a store holds only the latest entry per memory
    /// key. If a revocation was re-issued at a higher version,
    /// only the newer entry is visible here. Use
    /// [`RevocationList::collect_from_journal`] to see every
    /// revocation ever recorded.
    pub fn collect_from_store(
        store: &TwinMemoryStore,
        verifying_key: &VerifyingKey,
    ) -> (RevocationList, Vec<String>) {
        let mut list = RevocationList::new();
        let mut rejected = Vec::new();
        for (key, entry) in store.entries() {
            if !key.starts_with(REVOCATION_KEY_PREFIX) {
                continue;
            }
            match RevocationEntry::from_memory_entry(entry)
                .and_then(|r| r.verify(verifying_key).map(|()| r))
            {
                Ok(revocation) => {
                    list.insert(revocation);
                }
                Err(_) => rejected.push(key.clone()),
            }
        }
        (list, rejected)
    }

    /// Build a list from a journal: replay every committed
    /// `revocation.*` record, verify each signature, and keep
    /// the earliest revocation per subject. The journal keeps
    /// history the live store does not, so a revocation that a
    /// higher-version re-issue replaced in the store is still
    /// seen here, and the earliest date still wins.
    pub fn collect_from_journal(
        records: &[JournalRecord],
        verifying_key: &VerifyingKey,
    ) -> (RevocationList, Vec<String>) {
        let mut list = RevocationList::new();
        let mut rejected = Vec::new();
        let mut sorted: Vec<&JournalRecord> = records.iter().collect();
        sorted.sort_by_key(|r| r.seq);
        for record in sorted {
            if !record.committed {
                continue;
            }
            let entry = &record.entry;
            if !entry.key.starts_with(REVOCATION_KEY_PREFIX) {
                continue;
            }
            match RevocationEntry::from_memory_entry(entry)
                .and_then(|r| r.verify(verifying_key).map(|()| r))
            {
                Ok(revocation) => {
                    list.insert(revocation);
                }
                Err(_) => rejected.push(entry.key.clone()),
            }
        }
        (list, rejected)
    }
}

/// Is this device revoked, or is the key it presents revoked?
/// Convenience over [`RevocationList::is_revoked`].
pub fn is_revoked(
    list: &RevocationList,
    device_id: &DeviceId,
    public_key_hex: Option<&str>,
) -> bool {
    list.is_revoked(device_id, public_key_hex)
}

/// Prune a paired-device list against the revocation list.
/// Returns the kept devices and a report of what was dropped.
/// A revoked device is dropped even if it appears in an old
/// (pre-revocation) manifest — replaying an old manifest does
/// not un-revoke it. The caller re-signs the manifest with the
/// pruned list; this function does not sign anything.
///
/// Key-only revocations cannot prune a manifest entry, because
/// a [`PairedDevice`] carries no public key — they are enforced
/// by [`refuse_task_from`] instead.
pub fn apply_revocations(
    devices: &[PairedDevice],
    list: &RevocationList,
) -> (Vec<PairedDevice>, RevocationReport) {
    let mut kept = Vec::new();
    let mut report = RevocationReport::default();
    for device in devices {
        match list.get_for_device(&device.device_id) {
            Some(revocation) => report.dropped.push(DroppedDevice {
                device_id: device.device_id.clone(),
                reason: revocation.reason.clone(),
                revoked_from: revocation.revoked_from,
            }),
            None => kept.push(device.clone()),
        }
    }
    report.kept = kept.len();
    (kept, report)
}

/// The check a task router calls before giving work to a
/// device: refuse it if the device — or the key it presents —
/// is revoked. Returns `Ok(())` for a device that is not
/// revoked. A revoked device gets no work, whatever its trust
/// level or capability, and whether or not it is still listed
/// in some old manifest.
///
/// This is the check that must run before `acm_core::route_task`:
/// routing only looks at trust and capability, and a revoked
/// device can still be listed as paired in an old manifest.
pub fn refuse_task_from(
    list: &RevocationList,
    device_id: &DeviceId,
    public_key_hex: Option<&str>,
) -> Result<(), RevocationError> {
    if let Some(revocation) = list.get_for_device(device_id) {
        return Err(RevocationError::Revoked {
            device_id: Some(device_id.clone()),
            public_key_hex: revocation.public_key_hex.clone(),
            revoked_from: revocation.revoked_from,
            reason: revocation.reason.clone(),
        });
    }
    if let Some(key) = public_key_hex {
        if let Some(revocation) = list.get_for_key(key) {
            return Err(RevocationError::Revoked {
                device_id: revocation.device_id.clone(),
                public_key_hex: Some(key.to_string()),
                revoked_from: revocation.revoked_from,
                reason: revocation.reason.clone(),
            });
        }
    }
    Ok(())
}

/// Convenience for callers that hold a manifest: prune its
/// paired-device list against the revocation list. Returns the
/// kept devices and the report; the caller re-signs the
/// manifest with the pruned list.
pub fn prune_manifest_devices(
    devices: &[PairedDevice],
    list: &RevocationList,
) -> (Vec<PairedDevice>, RevocationReport) {
    apply_revocations(devices, list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TwinContext;
    use crate::identity::TwinIdentity;
    use crate::manifest::TwinProfile;
    use acm_core::TrustLevel;

    fn dev(name: &str) -> DeviceId {
        DeviceId(name.into())
    }

    fn paired(name: &str) -> PairedDevice {
        PairedDevice::new(dev(name), TrustLevel::Paired, name)
    }

    #[test]
    fn issue_verify_round_trip_through_memory_entry() {
        let twin = TwinIdentity::generate();
        let rev = issue_revocation(
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "lost",
            &dev("desktop"),
            1,
        )
        .unwrap();
        // The revocation verifies against the Twin's key.
        assert!(verify_revocation(&rev, &twin.verifying_key()).is_ok());
        assert!(rev.verify(&twin.verifying_key()).is_ok());
        // As a memory entry, it verifies with the existing
        // Twin Memory machinery, untouched.
        let entry = rev.to_memory_entry();
        assert_eq!(entry.key, "revocation.device.laptop-1");
        assert!(entry.verify(&twin.verifying_key()).is_ok());
        // And it parses back out of the entry unchanged.
        let back = RevocationEntry::from_memory_entry(&entry).unwrap();
        assert_eq!(back, rev);
        assert!(back.verify(&twin.verifying_key()).is_ok());
    }

    #[test]
    fn tampered_signature_rejected() {
        let twin = TwinIdentity::generate();
        let rev = issue_revocation(
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "lost",
            &dev("desktop"),
            1,
        )
        .unwrap();
        // Flip a byte in the signature.
        let mut bad = rev.clone();
        bad.signature[0] ^= 0xff;
        assert_eq!(
            bad.verify(&twin.verifying_key()),
            Err(RevocationError::BadSignature)
        );
        // Tamper with the reason after signing: the signature
        // no longer matches the memory payload.
        let mut tampered = rev.clone();
        tampered.reason = "not lost at all".to_string();
        assert_eq!(
            tampered.verify(&twin.verifying_key()),
            Err(RevocationError::BadSignature)
        );
        // Tamper with the date after signing.
        let mut tampered = rev.clone();
        tampered.revoked_from = 1;
        assert_eq!(
            tampered.verify(&twin.verifying_key()),
            Err(RevocationError::BadSignature)
        );
    }

    #[test]
    fn revocation_from_wrong_twin_rejected() {
        let twin = TwinIdentity::generate();
        let other_twin = TwinIdentity::generate();
        let rev = issue_revocation(
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "lost",
            &dev("desktop"),
            1,
        )
        .unwrap();
        // Valid under its own Twin, rejected under any other.
        assert!(rev.verify(&twin.verifying_key()).is_ok());
        assert_eq!(
            rev.verify(&other_twin.verifying_key()),
            Err(RevocationError::WrongTwin)
        );
        assert_eq!(
            verify_revocation(&rev, &other_twin.verifying_key()),
            Err(RevocationError::WrongTwin)
        );
    }

    #[test]
    fn issue_requires_a_subject() {
        let twin = TwinIdentity::generate();
        assert_eq!(
            issue_revocation(&twin, None, None, 1_700_000_000, "lost", &dev("desktop"), 1),
            Err(RevocationError::NoSubject)
        );
    }

    #[test]
    fn store_round_trip_and_collect() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        store
            .set(&twin, "pref.tone", "warm", false, &dev("desktop"))
            .unwrap();
        let rev = store_revocation(
            &mut store,
            &twin,
            Some(&dev("laptop-1")),
            Some("aabbcc"),
            1_700_000_000,
            "stolen",
            &dev("desktop"),
        )
        .unwrap();
        // The stored entry is a real signed memory entry.
        let stored = store.get("revocation.device.laptop-1").unwrap();
        assert_eq!(stored.signature, rev.signature);
        assert!(stored.verify(&twin.verifying_key()).is_ok());
        // Collecting from the store finds it, under both subjects.
        let (list, rejected) = RevocationList::collect_from_store(&store, &twin.verifying_key());
        assert!(rejected.is_empty());
        assert!(list.is_revoked_device(&dev("laptop-1")));
        assert!(list.is_revoked_key("aabbcc"));
        assert!(list.is_revoked(&dev("laptop-1"), Some("aabbcc")));
        assert!(!list.is_revoked_device(&dev("desktop")));
        assert!(!list.is_revoked_key("ddeeff"));
        assert!(!is_revoked(&list, &dev("desktop"), None));
        assert!(is_revoked(&list, &dev("desktop"), Some("aabbcc")));
    }

    #[test]
    fn is_revoked_lookup_by_device_or_key() {
        let twin = TwinIdentity::generate();
        let mut list = RevocationList::new();
        // Device-only revocation.
        let by_device = issue_revocation(
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "lost",
            &dev("desktop"),
            1,
        )
        .unwrap();
        // Key-only revocation.
        let by_key = issue_revocation(
            &twin,
            None,
            Some("deadbeef"),
            1_700_000_100,
            "key compromised",
            &dev("desktop"),
            1,
        )
        .unwrap();
        assert!(list.insert(by_device));
        assert!(list.insert(by_key));
        assert!(list.is_revoked_device(&dev("laptop-1")));
        assert!(list.is_revoked_key("deadbeef"));
        assert!(list.is_revoked(&dev("phone-2"), Some("deadbeef")));
        assert!(!list.is_revoked(&dev("phone-2"), Some("00000000")));
        assert!(!list.is_revoked(&dev("phone-2"), None));
    }

    #[test]
    fn apply_revocations_prunes_paired_list() {
        let twin = TwinIdentity::generate();
        let mut list = RevocationList::new();
        let rev = issue_revocation(
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "stolen",
            &dev("desktop"),
            1,
        )
        .unwrap();
        list.insert(rev);
        let devices = vec![paired("laptop-1"), paired("phone-2"), paired("desktop")];
        let (kept, report) = apply_revocations(&devices, &list);
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|d| d.device_id != dev("laptop-1")));
        assert_eq!(report.kept, 2);
        assert_eq!(report.dropped.len(), 1);
        assert_eq!(report.dropped[0].device_id, dev("laptop-1"));
        assert_eq!(report.dropped[0].reason, "stolen");
        assert_eq!(report.dropped[0].revoked_from, 1_700_000_000);
    }

    #[test]
    fn refuse_task_from_revoked_device() {
        let twin = TwinIdentity::generate();
        let mut list = RevocationList::new();
        let rev = issue_revocation(
            &twin,
            Some(&dev("laptop-1")),
            Some("aabbcc"),
            1_700_000_000,
            "stolen",
            &dev("desktop"),
            1,
        )
        .unwrap();
        list.insert(rev);
        // Revoked by device id, whatever trust it claims.
        assert!(matches!(
            refuse_task_from(&list, &dev("laptop-1"), None),
            Err(RevocationError::Revoked { .. })
        ));
        // Revoked by key, even under a different device id.
        assert!(matches!(
            refuse_task_from(&list, &dev("phone-2"), Some("aabbcc")),
            Err(RevocationError::Revoked { .. })
        ));
        // A clean device is refused nothing.
        assert!(refuse_task_from(&list, &dev("phone-2"), Some("00000000")).is_ok());
        assert!(refuse_task_from(&list, &dev("phone-2"), None).is_ok());
    }

    #[test]
    fn old_manifest_replayed_after_revocation_still_pruned() {
        let twin = TwinIdentity::generate();
        // An old manifest, signed before the revocation, still
        // lists the device as paired.
        let old_manifest = twin
            .sign_manifest(
                TwinProfile::new("Alex"),
                TwinContext::new(),
                vec![paired("laptop-1"), paired("phone-2")],
            )
            .unwrap();
        assert!(old_manifest.verify().is_ok());
        assert!(old_manifest.is_paired(&dev("laptop-1")));
        // Then the device is revoked.
        let mut list = RevocationList::new();
        let rev = issue_revocation(
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "stolen",
            &dev("desktop"),
            1,
        )
        .unwrap();
        list.insert(rev);
        // Replaying the old manifest's device list against the
        // revocation list drops the revoked device.
        let (kept, report) = apply_revocations(&old_manifest.devices, &list);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].device_id, dev("phone-2"));
        assert_eq!(report.dropped.len(), 1);
        assert_eq!(report.dropped[0].device_id, dev("laptop-1"));
    }

    #[test]
    fn merge_with_old_store_cannot_unrevoke() {
        let twin = TwinIdentity::generate();
        // Old store, from before the revocation: no revocation.
        let mut old = TwinMemoryStore::new(&twin);
        old.set(&twin, "pref.tone", "warm", false, &dev("desktop"))
            .unwrap();
        // New store, with the revocation.
        let mut new = TwinMemoryStore::new(&twin);
        store_revocation(
            &mut new,
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "stolen",
            &dev("desktop"),
        )
        .unwrap();
        // Merging the old store into the new one: revocation survives.
        let report = new.merge(&old, TrustLevel::Paired);
        assert!(report.rejected.is_empty());
        let (list, _) = RevocationList::collect_from_store(&new, &twin.verifying_key());
        assert!(list.is_revoked_device(&dev("laptop-1")));
        // Merging the new store into the old one: revocation propagates.
        let report = old.merge(&new, TrustLevel::Paired);
        assert!(report.rejected.is_empty());
        let (list, _) = RevocationList::collect_from_store(&old, &twin.verifying_key());
        assert!(list.is_revoked_device(&dev("laptop-1")));
        // Even from an untrusted peer: revocations are non-private,
        // so they are not dropped the way private entries are.
        let mut stranger = TwinMemoryStore::new(&twin);
        let report = stranger.merge(&new, TrustLevel::Untrusted);
        assert!(report.rejected.is_empty());
        let (list, _) = RevocationList::collect_from_store(&stranger, &twin.verifying_key());
        assert!(list.is_revoked_device(&dev("laptop-1")));
    }

    #[test]
    fn journal_replay_after_revocation_keeps_revocation() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        store
            .set(&twin, "pref.tone", "warm", false, &dev("desktop"))
            .unwrap();
        store_revocation(
            &mut store,
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "stolen",
            &dev("desktop"),
        )
        .unwrap();
        let journal = store.journal().to_vec();
        let twin_id = store.twin_id().clone();
        let key = twin.public_key_bytes();
        drop(store); // the device dies
                     // Replay the journal on wake-up.
        let (rebuilt, conflicts) = TwinMemoryStore::replay(&journal, &twin_id, key).unwrap();
        assert!(conflicts.is_empty());
        let (list, rejected) = RevocationList::collect_from_store(&rebuilt, &twin.verifying_key());
        assert!(rejected.is_empty());
        assert!(list.is_revoked_device(&dev("laptop-1")));
        // Collecting straight from the journal agrees.
        let (from_journal, _) =
            RevocationList::collect_from_journal(&journal, &twin.verifying_key());
        assert!(from_journal.is_revoked_device(&dev("laptop-1")));
    }

    #[test]
    fn merge_keeps_earliest_revocation_date() {
        let twin = TwinIdentity::generate();
        let later = issue_revocation(
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_500,
            "stolen",
            &dev("desktop"),
            2,
        )
        .unwrap();
        let earlier = issue_revocation(
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "stolen",
            &dev("desktop"),
            1,
        )
        .unwrap();
        // Later first, then earlier: earliest must win.
        let mut list = RevocationList::new();
        list.insert(later.clone());
        list.insert(earlier.clone());
        assert_eq!(
            list.get_for_device(&dev("laptop-1")).unwrap().revoked_from,
            1_700_000_000
        );
        // And the other order: earliest first, later must not move it.
        let mut list2 = RevocationList::new();
        list2.insert(earlier);
        list2.insert(later);
        assert_eq!(
            list2.get_for_device(&dev("laptop-1")).unwrap().revoked_from,
            1_700_000_000
        );
        // Merging two lists keeps the earliest too.
        let mut a = RevocationList::new();
        a.insert(
            issue_revocation(
                &twin,
                Some(&dev("laptop-1")),
                None,
                1_700_000_500,
                "stolen",
                &dev("desktop"),
                2,
            )
            .unwrap(),
        );
        let mut b = RevocationList::new();
        b.insert(
            issue_revocation(
                &twin,
                Some(&dev("laptop-1")),
                None,
                1_700_000_000,
                "stolen",
                &dev("desktop"),
                1,
            )
            .unwrap(),
        );
        a.merge(&b);
        assert_eq!(
            a.get_for_device(&dev("laptop-1")).unwrap().revoked_from,
            1_700_000_000
        );
        // Merging an empty (old, pre-revocation) list drops nothing.
        let empty = RevocationList::new();
        a.merge(&empty);
        assert!(a.is_revoked_device(&dev("laptop-1")));
    }

    #[test]
    fn journal_collect_keeps_earliest_across_reissue() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        // First revocation, dated earlier.
        store_revocation(
            &mut store,
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "lost",
            &dev("desktop"),
        )
        .unwrap();
        // Re-issued later, at a higher version with a later date.
        // The live store keeps only the newer entry...
        store_revocation(
            &mut store,
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_500,
            "lost",
            &dev("desktop"),
        )
        .unwrap();
        assert_eq!(store.get("revocation.device.laptop-1").unwrap().version, 2);
        // ...but the journal still holds both, and collecting
        // from it keeps the earliest date.
        let (from_journal, _) =
            RevocationList::collect_from_journal(store.journal(), &twin.verifying_key());
        assert_eq!(
            from_journal
                .get_for_device(&dev("laptop-1"))
                .unwrap()
                .revoked_from,
            1_700_000_000
        );
    }

    #[test]
    fn collect_rejects_tampered_and_wrong_twin_entries() {
        let twin = TwinIdentity::generate();
        let other_twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        store_revocation(
            &mut store,
            &twin,
            Some(&dev("laptop-1")),
            None,
            1_700_000_000,
            "stolen",
            &dev("desktop"),
        )
        .unwrap();
        // A revocation from another Twin, smuggled into this
        // store's entries, is rejected, not applied.
        let foreign = issue_revocation(
            &other_twin,
            Some(&dev("phone-2")),
            None,
            1_700_000_000,
            "stolen",
            &dev("desktop"),
            1,
        )
        .unwrap();
        let mut other_store = TwinMemoryStore::new(&other_twin);
        store_revocation(
            &mut other_store,
            &other_twin,
            Some(&dev("phone-2")),
            None,
            1_700_000_000,
            "stolen",
            &dev("desktop"),
        )
        .unwrap();
        let report = store.merge(&other_store, TrustLevel::Paired);
        assert_eq!(
            report.rejected,
            vec!["revocation.device.phone-2".to_string()]
        );
        let (list, rejected) = RevocationList::collect_from_store(&store, &twin.verifying_key());
        assert!(rejected.is_empty());
        assert!(list.is_revoked_device(&dev("laptop-1")));
        assert!(!list.is_revoked_device(&dev("phone-2")));
        // The foreign entry on its own does not verify here.
        assert_eq!(
            foreign.verify(&twin.verifying_key()),
            Err(RevocationError::WrongTwin)
        );
    }

    #[test]
    fn non_revocation_memory_entry_is_not_a_revocation() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let entry = store
            .set(&twin, "pref.tone", "warm", false, &dev("desktop"))
            .unwrap()
            .clone();
        assert_eq!(
            RevocationEntry::from_memory_entry(&entry),
            Err(RevocationError::NotARevocation)
        );
    }
}
