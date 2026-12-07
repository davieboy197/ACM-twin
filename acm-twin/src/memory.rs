//! Twin Memory: a versioned memory store that travels with the Twin.
//!
//! The problem, from THINK_TANK.md: an AI agent forgets everything
//! when its device dies, or when you move to another device. Its
//! memory lives in one place, in one app, and it does not travel
//! with you. Twin Memory is the fix at the narrow-slice scale:
//! memories are keyed entries — key, value, version, the device
//! that wrote them — signed by the Twin, merged with the same
//! rules as `TwinContext`, journaled so a device that dies
//! mid-write replays the journal on wake-up, and synced between
//! two stores without ever leaking private memory to an
//! untrusted peer.
//!
//! The sync thinking is borrowed from chaz (arcuru/chaz,
//! AGPL-3.0) — see `INTEGRATION.md` — where sessions and agent
//! state survive restarts in Eidetica, a decentralised
//! Merkle-CRDT database, and where sync bugs were the hardest
//! part to iron out. Chaz's lesson, learned the expensive way,
//! is that sync must converge: after a merge, both sides must
//! agree, nothing may be lost, and nothing may be silently
//! overwritten. This module implements that lesson in a much
//! smaller shape: a versioned merge with reported conflicts,
//! plus a journal. No Eidetica code was used here — its licence
//! (AGPL-3.0) is incompatible with this repo's Apache-2.0
//! licence — and no code was copied from chaz. The patterns
//! were re-implemented from scratch, in Rust, to fit the Twin.
//!
//! What this is NOT: a synced database. There is no network
//! transport here — `merge` takes another store in memory, and
//! the caller moves stores between devices (a file, for now).
//! There is no CRDT, no vector search, no embeddings, no RAG —
//! that lives in `acm-ai` already. Highest-version-wins plus
//! reported conflicts is not a full CRDT: two devices editing
//! the same key at the same version will disagree until a human
//! resolves the conflict, and this module says so instead of
//! pretending otherwise.
//!
//! Memory locality: every entry is tagged with where its
//! embeddings/computation live — [`MemoryLocality::OnDevice`]
//! (pinned to the device that wrote it) or
//! [`MemoryLocality::Mesh`] (lives on the mesh and may travel).
//! The tag is store-side policy metadata, not part of the signed
//! entry: `SignedMemoryEntry` is also constructed by revocation
//! code, so its shape cannot grow here. What IS signed and
//! enforced is the `private` flag. The outbound gate —
//! [`TwinMemoryStore::outbound_entries`] — is the code path that
//! decides what leaves a device: OnDevice entries never leave,
//! and private entries never go to an untrusted peer. A tag can
//! only pin or unpin a public entry; it can never leak a private
//! one, because the private rule does not depend on the tag.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use acm_core::device::{DeviceId, TrustLevel};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::identity::{TwinId, TwinIdentity};

/// Where a memory entry's embeddings/computation live.
///
/// - [`MemoryLocality::OnDevice`]: pinned to the device that wrote
///   it. The entry never leaves that device — see
///   [`TwinMemoryStore::outbound_entries`].
/// - [`MemoryLocality::Mesh`]: lives on the mesh. The entry may
///   travel to another device, subject to the private rule: a
///   private entry never goes to an untrusted peer.
///
/// The tag is local policy, not a security boundary — the security
/// boundary is the signed `private` flag on the entry. A flipped
/// tag can at worst send a public entry that was meant to stay
/// put; it cannot leak a private entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLocality {
    OnDevice,
    Mesh,
}

impl Default for MemoryLocality {
    /// The safe default: a fresh local write stays here.
    fn default() -> Self {
        Self::OnDevice
    }
}

/// Errors from Twin Memory.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MemoryError {
    #[error("cannot read or write the memory file: {0}")]
    Io(String),
    #[error("the memory file is damaged or truncated: {0}")]
    Corrupt(String),
    #[error("unsupported memory file version {0}; this code reads version 1 only")]
    UnsupportedVersion(u32),
    #[error("a memory entry failed signature verification")]
    BadSignature,
    #[error("a memory entry belongs to a different Twin")]
    WrongTwin,
}

/// The bytes that get signed for a memory entry. The format
/// string is part of the signed payload: changing it invalidates
/// old signatures, which is the point — a signature must not
/// verify against a different meaning of the same bytes.
fn entry_payload(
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

/// One memory: key, value, version, the device that wrote it,
/// whether it is private, and the Twin's signature over all of
/// that. A signature proves the Twin wrote it — it does not
/// prove the value is true, and it does not prove the writer
/// should be trusted. Trust comes from pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedMemoryEntry {
    pub key: String,
    pub value: String,
    pub version: u64,
    pub device_id: DeviceId,
    pub twin_id: TwinId,
    /// Private entries never sync to an untrusted peer. This
    /// is the memory equivalent of a private task never going
    /// to an untrusted device.
    pub private: bool,
    pub signature: Vec<u8>,
}

impl SignedMemoryEntry {
    /// Verify this entry against the Twin's public key. Fails
    /// if the value, version, device, privacy flag or Twin ID
    /// was changed after signing.
    pub fn verify(&self, verifying_key: &VerifyingKey) -> Result<(), MemoryError> {
        let payload = entry_payload(
            &self.twin_id,
            &self.key,
            &self.value,
            self.version,
            &self.device_id,
            self.private,
        );
        let sig = Signature::from_slice(&self.signature).map_err(|_| MemoryError::BadSignature)?;
        verifying_key
            .verify(&payload, &sig)
            .map_err(|_| MemoryError::BadSignature)
    }
}

/// One journal record: a write, and whether it finished.
/// A record with `committed: false` is a write that started
/// and never finished — the device died mid-write. Replay
/// skips it, so a half-written memory never appears.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalRecord {
    pub seq: u64,
    pub entry: SignedMemoryEntry,
    pub committed: bool,
}

/// What a merge did. Every outcome is reported — nothing in a
/// merge is silent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// Keys taken from the other store (new, or higher version).
    pub applied: Vec<String>,
    /// Keys where both sides had the same version with a
    /// different value. The local value was kept.
    pub conflicts: Vec<String>,
    /// Private keys dropped because the peer is untrusted.
    /// They were not read, not stored, not leaked.
    pub dropped_private: Vec<String>,
    /// Keys rejected because the signature did not verify, or
    /// the entry belongs to a different Twin.
    pub rejected: Vec<String>,
}

/// The on-disk format. Version 1. `localities` is new: files
/// written before it existed load with every entry defaulting to
/// [`MemoryLocality::OnDevice`] — the safe direction.
#[derive(Debug, Serialize, Deserialize)]
struct PersistedMemoryStore {
    version: u32,
    twin_id: TwinId,
    verifying_key_bytes: Vec<u8>,
    entries: Vec<SignedMemoryEntry>,
    journal: Vec<JournalRecord>,
    #[serde(default)]
    localities: BTreeMap<String, MemoryLocality>,
}

/// A versioned memory store for one Twin.
///
/// Entries are signed by the Twin, merged with the TwinContext
/// rules (higher version wins; same-version different-value is
/// a reported conflict, never silently overwritten), and every
/// write is journaled so a device that dies mid-write can
/// replay the journal on wake-up.
#[derive(Debug, Clone)]
pub struct TwinMemoryStore {
    twin_id: TwinId,
    verifying_key_bytes: [u8; 32],
    entries: BTreeMap<String, SignedMemoryEntry>,
    journal: Vec<JournalRecord>,
    next_seq: u64,
    /// Where each entry's embeddings/computation live. Entries
    /// with no tag here default to [`MemoryLocality::OnDevice`].
    localities: BTreeMap<String, MemoryLocality>,
}

impl TwinMemoryStore {
    /// A new, empty store for this Twin.
    pub fn new(identity: &TwinIdentity) -> Self {
        Self {
            twin_id: identity.twin_id(),
            verifying_key_bytes: identity.public_key_bytes(),
            entries: BTreeMap::new(),
            journal: Vec::new(),
            next_seq: 1,
            localities: BTreeMap::new(),
        }
    }

    pub fn twin_id(&self) -> &TwinId {
        &self.twin_id
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&SignedMemoryEntry> {
        self.entries.get(key)
    }

    pub fn entries(&self) -> &BTreeMap<String, SignedMemoryEntry> {
        &self.entries
    }

    /// The journal, in order. Replay it after a simulated kill
    /// with [`TwinMemoryStore::replay`].
    pub fn journal(&self) -> &[JournalRecord] {
        &self.journal
    }

    fn verifying_key(&self) -> Result<VerifyingKey, MemoryError> {
        VerifyingKey::from_bytes(&self.verifying_key_bytes).map_err(|_| MemoryError::BadSignature)
    }

    /// Where this entry's embeddings/computation live. Entries
    /// with no tag default to [`MemoryLocality::OnDevice`].
    pub fn locality_of(&self, key: &str) -> MemoryLocality {
        self.localities.get(key).copied().unwrap_or_default()
    }

    /// The outbound gate: the code path that decides whether one
    /// entry may leave this device for a peer of the given trust.
    /// - An [`MemoryLocality::OnDevice`] entry never leaves: its
    ///   embeddings/computation are pinned to this device.
    /// - A private entry never goes to an untrusted peer.
    /// - Anything else may leave.
    ///
    /// A future sync transport must build what it sends with
    /// [`TwinMemoryStore::outbound_entries`], not by reading
    /// `entries()` directly — reading the map bypasses this gate.
    pub fn can_leave_device(&self, key: &str, peer_trust: TrustLevel) -> bool {
        let Some(entry) = self.entries.get(key) else {
            return false;
        };
        if self.locality_of(key) == MemoryLocality::OnDevice {
            return false;
        }
        if entry.private && peer_trust == TrustLevel::Untrusted {
            return false;
        }
        true
    }

    /// The entries that may leave this device for a peer of the
    /// given trust, in key order. This is the list a sync
    /// transport sends — nothing else leaves the device.
    pub fn outbound_entries(&self, peer_trust: TrustLevel) -> Vec<&SignedMemoryEntry> {
        self.entries
            .keys()
            .filter(|key| self.can_leave_device(key, peer_trust))
            .filter_map(|key| self.entries.get(key))
            .collect()
    }

    /// Write a memory. The version bumps by 1 for an existing
    /// key, starts at 1 for a new key. The entry is signed by
    /// the Twin and the write is journaled as committed before
    /// this returns. The entry is tagged
    /// [`MemoryLocality::OnDevice`]: a fresh local write stays
    /// here unless the caller says otherwise with
    /// [`TwinMemoryStore::set_with_locality`].
    pub fn set(
        &mut self,
        identity: &TwinIdentity,
        key: &str,
        value: &str,
        private: bool,
        device_id: &DeviceId,
    ) -> Result<&SignedMemoryEntry, MemoryError> {
        self.set_with_locality(
            identity,
            key,
            value,
            private,
            device_id,
            MemoryLocality::OnDevice,
        )
    }

    /// Write a memory with an explicit locality tag. Same rules
    /// as [`TwinMemoryStore::set`], plus the tag: use
    /// [`MemoryLocality::Mesh`] only for entries whose
    /// embeddings/computation are meant to live on the mesh and
    /// travel between devices.
    pub fn set_with_locality(
        &mut self,
        identity: &TwinIdentity,
        key: &str,
        value: &str,
        private: bool,
        device_id: &DeviceId,
        locality: MemoryLocality,
    ) -> Result<&SignedMemoryEntry, MemoryError> {
        if identity.twin_id() != self.twin_id {
            return Err(MemoryError::WrongTwin);
        }
        let version = self.entries.get(key).map(|e| e.version + 1).unwrap_or(1);
        let entry = sign_entry(identity, key, value, version, device_id, private)?;
        let record = JournalRecord {
            seq: self.next_seq,
            entry: entry.clone(),
            committed: true,
        };
        self.next_seq += 1;
        self.journal.push(record);
        self.localities.insert(key.to_string(), locality);
        self.entries.insert(key.to_string(), entry);
        Ok(self.entries.get(key).unwrap())
    }

    /// Merge another store into this one — the sync step.
    ///
    /// `peer_trust` is how much this side trusts the peer the
    /// other store came from. An untrusted peer's private
    /// entries are dropped, not read and not stored.
    ///
    /// For each entry, in key order:
    /// - the signature is verified first; a bad signature or a
    ///   different Twin means the entry is rejected, not applied.
    /// - a private entry from an untrusted peer is dropped.
    /// - a missing key is taken; a higher version replaces;
    ///   a lower version is ignored.
    /// - the same version with a different value is a conflict:
    ///   the local value is kept and the key is reported.
    ///   It is never silently overwritten.
    ///
    /// Applied entries are journaled as committed, so a later
    /// replay reproduces the merged store.
    pub fn merge(&mut self, other: &TwinMemoryStore, peer_trust: TrustLevel) -> MergeReport {
        let mut report = MergeReport::default();
        let key = match self.verifying_key() {
            Ok(k) => k,
            Err(_) => {
                report.rejected = other.entries.keys().cloned().collect();
                return report;
            }
        };
        for (name, entry) in &other.entries {
            if entry.twin_id != self.twin_id {
                report.rejected.push(name.clone());
                continue;
            }
            if entry.verify(&key).is_err() {
                report.rejected.push(name.clone());
                continue;
            }
            if entry.private && peer_trust == TrustLevel::Untrusted {
                report.dropped_private.push(name.clone());
                continue;
            }
            match self.entries.get(name) {
                None => {
                    self.apply_entry(entry);
                    report.applied.push(name.clone());
                }
                Some(local) if entry.version > local.version => {
                    self.apply_entry(entry);
                    report.applied.push(name.clone());
                }
                Some(local) if entry.version == local.version && entry.value != local.value => {
                    report.conflicts.push(name.clone());
                }
                _ => {}
            }
        }
        report
    }

    /// Apply an entry that has already passed verification, and
    /// journal it as committed. The entry arrived over the mesh,
    /// so it is tagged [`MemoryLocality::Mesh`]: its
    /// embeddings/computation live on the mesh, not pinned to
    /// this device.
    fn apply_entry(&mut self, entry: &SignedMemoryEntry) {
        let record = JournalRecord {
            seq: self.next_seq,
            entry: entry.clone(),
            committed: true,
        };
        self.next_seq += 1;
        self.journal.push(record);
        self.localities
            .insert(entry.key.clone(), MemoryLocality::Mesh);
        self.entries.insert(entry.key.clone(), entry.clone());
    }

    /// Replay a journal after a device died — the wake-up step.
    /// Committed records are applied in sequence order, with
    /// the merge rules (higher version wins, same-version
    /// conflicts keep the first value seen and are reported).
    /// Uncommitted records — writes that never finished — are
    /// skipped, so a half-written memory never appears.
    /// Returns the rebuilt store and the conflicting keys, if any.
    pub fn replay(
        records: &[JournalRecord],
        twin_id: &TwinId,
        verifying_key_bytes: [u8; 32],
    ) -> Result<(Self, Vec<String>), MemoryError> {
        let key = VerifyingKey::from_bytes(&verifying_key_bytes)
            .map_err(|_| MemoryError::BadSignature)?;
        let mut store = Self {
            twin_id: twin_id.clone(),
            verifying_key_bytes,
            entries: BTreeMap::new(),
            journal: Vec::new(),
            next_seq: 1,
            // The journal carries no locality tags, so rebuilt
            // entries default to OnDevice — the safe direction:
            // after a crash, nothing is assumed to live on the
            // mesh until it is re-shared.
            localities: BTreeMap::new(),
        };
        let mut sorted: Vec<&JournalRecord> = records.iter().collect();
        sorted.sort_by_key(|r| r.seq);
        let mut conflicts = Vec::new();
        for record in sorted {
            if !record.committed {
                continue;
            }
            if record.entry.twin_id != *twin_id {
                return Err(MemoryError::WrongTwin);
            }
            record.entry.verify(&key)?;
            match store.entries.get(&record.entry.key) {
                None => {
                    store
                        .entries
                        .insert(record.entry.key.clone(), record.entry.clone());
                    store.journal.push(record.clone());
                    store.next_seq = store.next_seq.max(record.seq + 1);
                }
                Some(local) if record.entry.version > local.version => {
                    store
                        .entries
                        .insert(record.entry.key.clone(), record.entry.clone());
                    store.journal.push(record.clone());
                    store.next_seq = store.next_seq.max(record.seq + 1);
                }
                Some(local)
                    if record.entry.version == local.version
                        && record.entry.value != local.value =>
                {
                    conflicts.push(record.entry.key.clone());
                }
                _ => {}
            }
        }
        Ok((store, conflicts))
    }

    /// Save the store (entries + journal + locality tags) to a
    /// file, as JSON. The caller chooses the path — one file per
    /// Twin/store.
    pub fn save(&self, path: &Path) -> Result<(), MemoryError> {
        let persisted = PersistedMemoryStore {
            version: 1,
            twin_id: self.twin_id.clone(),
            verifying_key_bytes: self.verifying_key_bytes.to_vec(),
            entries: self.entries.values().cloned().collect(),
            journal: self.journal.clone(),
            localities: self.localities.clone(),
        };
        let json = serde_json::to_string_pretty(&persisted)
            .map_err(|e| MemoryError::Corrupt(e.to_string()))?;
        fs::write(path, json).map_err(|e| MemoryError::Io(e.to_string()))?;
        Ok(())
    }

    /// Load a store from a file written by [`TwinMemoryStore::save`].
    /// A missing file is an I/O error; a damaged, truncated or
    /// wrong-version file is an error — never silently treated
    /// as an empty store. Loaded entries are signature-checked;
    /// a bad signature fails the load.
    pub fn load(path: &Path) -> Result<Self, MemoryError> {
        let text = fs::read_to_string(path).map_err(|e| MemoryError::Io(e.to_string()))?;
        if text.trim().is_empty() {
            return Err(MemoryError::Corrupt("memory file is empty".to_string()));
        }
        let persisted: PersistedMemoryStore =
            serde_json::from_str(&text).map_err(|e| MemoryError::Corrupt(e.to_string()))?;
        if persisted.version != 1 {
            return Err(MemoryError::UnsupportedVersion(persisted.version));
        }
        let key_bytes: [u8; 32] = persisted
            .verifying_key_bytes
            .try_into()
            .map_err(|_| MemoryError::Corrupt("verifying key is not 32 bytes".to_string()))?;
        let key = VerifyingKey::from_bytes(&key_bytes).map_err(|_| MemoryError::BadSignature)?;
        let mut store = Self {
            twin_id: persisted.twin_id.clone(),
            verifying_key_bytes: key_bytes,
            entries: BTreeMap::new(),
            journal: persisted.journal.clone(),
            next_seq: persisted
                .journal
                .iter()
                .map(|r| r.seq + 1)
                .max()
                .unwrap_or(1),
            localities: persisted.localities,
        };
        for entry in persisted.entries {
            if entry.twin_id != persisted.twin_id {
                return Err(MemoryError::WrongTwin);
            }
            entry.verify(&key)?;
            store.entries.insert(entry.key.clone(), entry);
        }
        Ok(store)
    }
}

/// Sign one memory entry with the Twin's key.
fn sign_entry(
    identity: &TwinIdentity,
    key: &str,
    value: &str,
    version: u64,
    device_id: &DeviceId,
    private: bool,
) -> Result<SignedMemoryEntry, MemoryError> {
    let twin_id = identity.twin_id();
    let payload = entry_payload(&twin_id, key, value, version, device_id, private);
    let signature = identity.sign_bytes(&payload);
    Ok(SignedMemoryEntry {
        key: key.to_string(),
        value: value.to_string(),
        version,
        device_id: device_id.clone(),
        twin_id,
        private,
        signature,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::device::DeviceId;

    fn dev(name: &str) -> DeviceId {
        DeviceId(name.into())
    }

    fn store_with(twin: &TwinIdentity) -> TwinMemoryStore {
        TwinMemoryStore::new(twin)
    }

    #[test]
    fn set_signs_and_verifies() {
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        let e = s
            .set(&twin, "pref.colour", "blue", false, &dev("desktop"))
            .unwrap();
        assert_eq!(e.version, 1);
        assert_eq!(e.value, "blue");
        assert!(e.verify(&twin.verifying_key()).is_ok());
        s.set(&twin, "pref.colour", "green", false, &dev("desktop"))
            .unwrap();
        assert_eq!(s.get("pref.colour").unwrap().version, 2);
        assert_eq!(s.get("pref.colour").unwrap().value, "green");
    }

    #[test]
    fn tampered_entry_fails_verification() {
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        let mut e = s
            .set(&twin, "pref.colour", "blue", false, &dev("desktop"))
            .unwrap()
            .clone();
        e.value = "red".to_string();
        assert!(matches!(
            e.verify(&twin.verifying_key()),
            Err(MemoryError::BadSignature)
        ));
    }

    #[test]
    fn merge_takes_higher_version_and_reports_conflict() {
        let twin = TwinIdentity::generate();
        let mut a = store_with(&twin);
        a.set(&twin, "fact.city", "Hometown", false, &dev("desktop"))
            .unwrap();
        let mut b = store_with(&twin);
        b.set(&twin, "fact.city", "Hometown", false, &dev("laptop"))
            .unwrap();
        b.set(&twin, "fact.city", "London", false, &dev("laptop"))
            .unwrap();
        let report = a.merge(&b, TrustLevel::Paired);
        assert!(report.conflicts.is_empty());
        assert_eq!(a.get("fact.city").unwrap().value, "London");
        assert_eq!(a.get("fact.city").unwrap().version, 2);

        // Same version, different value: conflict, local kept.
        let mut c = store_with(&twin);
        c.set(&twin, "pref.tone", "warm", false, &dev("laptop"))
            .unwrap();
        let mut d = store_with(&twin);
        d.set(&twin, "pref.tone", "direct", false, &dev("desktop"))
            .unwrap();
        let report = d.merge(&c, TrustLevel::Paired);
        assert_eq!(report.conflicts, vec!["pref.tone".to_string()]);
        assert_eq!(d.get("pref.tone").unwrap().value, "direct");
    }

    #[test]
    fn merge_drops_private_entries_from_untrusted_peer() {
        let twin = TwinIdentity::generate();
        let mut a = store_with(&twin);
        let mut b = store_with(&twin);
        b.set(&twin, "secret.pin", "1234", true, &dev("laptop"))
            .unwrap();
        b.set(&twin, "fact.city", "London", false, &dev("laptop"))
            .unwrap();
        let report = a.merge(&b, TrustLevel::Untrusted);
        assert_eq!(report.dropped_private, vec!["secret.pin".to_string()]);
        assert!(a.get("secret.pin").is_none());
        assert_eq!(a.get("fact.city").unwrap().value, "London");

        // The same private entry from a paired peer is taken.
        let mut c = store_with(&twin);
        let report = c.merge(&b, TrustLevel::Paired);
        assert!(report.dropped_private.is_empty());
        assert_eq!(c.get("secret.pin").unwrap().value, "1234");
    }

    #[test]
    fn merge_rejects_bad_signature_and_wrong_twin() {
        let twin = TwinIdentity::generate();
        let other_twin = TwinIdentity::generate();
        let mut a = store_with(&twin);
        let mut b = store_with(&other_twin);
        b.set(&other_twin, "fact.city", "London", false, &dev("laptop"))
            .unwrap();
        // b's entries belong to a different Twin: rejected, not applied.
        let report = a.merge(&b, TrustLevel::Paired);
        assert_eq!(report.rejected, vec!["fact.city".to_string()]);
        assert!(a.get("fact.city").is_none());
    }

    #[test]
    fn journal_replay_after_simulated_kill() {
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        s.set(&twin, "pref.colour", "blue", false, &dev("desktop"))
            .unwrap();
        s.set(&twin, "fact.city", "London", false, &dev("desktop"))
            .unwrap();
        s.set(&twin, "pref.colour", "green", false, &dev("laptop"))
            .unwrap();
        let journal = s.journal().to_vec();
        let twin_id = s.twin_id().clone();
        let key = twin.public_key_bytes();
        drop(s); // the device dies
        let (rebuilt, conflicts) = TwinMemoryStore::replay(&journal, &twin_id, key).unwrap();
        assert!(conflicts.is_empty());
        assert_eq!(rebuilt.get("pref.colour").unwrap().value, "green");
        assert_eq!(rebuilt.get("pref.colour").unwrap().version, 2);
        assert_eq!(rebuilt.get("fact.city").unwrap().value, "London");
        assert_eq!(rebuilt.len(), 2);
    }

    #[test]
    fn replay_skips_uncommitted_mid_write_record() {
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        s.set(&twin, "pref.colour", "blue", false, &dev("desktop"))
            .unwrap();
        // A write that started and never finished: the journal
        // record exists, but committed is false. The entry was
        // signed, then the value was changed mid-write and the
        // write never completed — replay must skip it entirely.
        let mut journal = s.journal().to_vec();
        let mut half_written =
            sign_entry(&twin, "secret.pin", "1234", 1, &dev("desktop"), true).unwrap();
        half_written.value = "9999".to_string(); // never signed like this
        journal.push(JournalRecord {
            seq: 99,
            entry: half_written,
            committed: false,
        });
        let twin_id = s.twin_id().clone();
        let key = twin.public_key_bytes();
        drop(s);
        let (rebuilt, _) = TwinMemoryStore::replay(&journal, &twin_id, key).unwrap();
        assert!(rebuilt.get("secret.pin").is_none());
        assert_eq!(rebuilt.get("pref.colour").unwrap().value, "blue");
    }

    #[test]
    fn file_save_load_round_trip() {
        let path = std::env::temp_dir().join("acm-twin-memory-test-round-trip.json");
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        s.set(&twin, "pref.colour", "blue", true, &dev("desktop"))
            .unwrap();
        s.save(&path).unwrap();
        drop(s);
        let loaded = TwinMemoryStore::load(&path).unwrap();
        assert_eq!(loaded.get("pref.colour").unwrap().value, "blue");
        assert!(loaded.get("pref.colour").unwrap().private);
        assert_eq!(loaded.journal().len(), 1);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn corrupted_file_is_an_error_not_an_empty_store() {
        let path = std::env::temp_dir().join("acm-twin-memory-test-corrupt.json");
        fs::write(&path, "{\"version\": 1, \"twin_id\": \"abc").unwrap();
        let err = TwinMemoryStore::load(&path).unwrap_err();
        assert!(matches!(err, MemoryError::Corrupt(_)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn fresh_local_write_defaults_to_on_device() {
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        s.set(&twin, "pref.colour", "blue", false, &dev("desktop"))
            .unwrap();
        assert_eq!(s.locality_of("pref.colour"), MemoryLocality::OnDevice);
        assert!(!s.can_leave_device("pref.colour", TrustLevel::Paired));
        assert!(s.outbound_entries(TrustLevel::Paired).is_empty());
    }

    #[test]
    fn outbound_gate_private_mesh_never_goes_to_untrusted() {
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        s.set_with_locality(
            &twin,
            "secret.pin",
            "1234",
            true,
            &dev("desktop"),
            MemoryLocality::Mesh,
        )
        .unwrap();
        s.set_with_locality(
            &twin,
            "fact.city",
            "London",
            false,
            &dev("desktop"),
            MemoryLocality::Mesh,
        )
        .unwrap();
        // Private mesh entry: blocked for untrusted, allowed for paired.
        assert!(!s.can_leave_device("secret.pin", TrustLevel::Untrusted));
        assert!(s.can_leave_device("secret.pin", TrustLevel::Paired));
        let to_untrusted: Vec<&str> = s
            .outbound_entries(TrustLevel::Untrusted)
            .iter()
            .map(|e| e.key.as_str())
            .collect();
        assert_eq!(to_untrusted, vec!["fact.city"]);
        let to_paired: Vec<&str> = s
            .outbound_entries(TrustLevel::Paired)
            .iter()
            .map(|e| e.key.as_str())
            .collect();
        assert_eq!(to_paired, vec!["fact.city", "secret.pin"]);
    }

    #[test]
    fn on_device_entry_never_leaves_even_for_paired_peer() {
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        s.set_with_locality(
            &twin,
            "note.local",
            "stays here",
            false,
            &dev("desktop"),
            MemoryLocality::OnDevice,
        )
        .unwrap();
        assert!(!s.can_leave_device("note.local", TrustLevel::PairedWithEnclave));
        assert!(s.outbound_entries(TrustLevel::Paired).is_empty());
    }

    #[test]
    fn merged_entries_are_tagged_mesh_and_can_travel_on() {
        let twin = TwinIdentity::generate();
        let mut a = store_with(&twin);
        a.set_with_locality(
            &twin,
            "fact.city",
            "London",
            false,
            &dev("desktop"),
            MemoryLocality::Mesh,
        )
        .unwrap();
        let mut b = store_with(&twin);
        let report = b.merge(&a, TrustLevel::Paired);
        assert!(report.applied.contains(&"fact.city".to_string()));
        // It arrived over the mesh, so it is tagged Mesh here.
        assert_eq!(b.locality_of("fact.city"), MemoryLocality::Mesh);
        assert!(b.can_leave_device("fact.city", TrustLevel::Untrusted));
    }

    #[test]
    fn locality_tags_survive_save_and_load() {
        let path = std::env::temp_dir().join("acm-twin-memory-test-locality.json");
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        s.set_with_locality(
            &twin,
            "fact.city",
            "London",
            false,
            &dev("desktop"),
            MemoryLocality::Mesh,
        )
        .unwrap();
        s.set(&twin, "pref.colour", "blue", false, &dev("desktop"))
            .unwrap();
        s.save(&path).unwrap();
        drop(s);
        let loaded = TwinMemoryStore::load(&path).unwrap();
        assert_eq!(loaded.locality_of("fact.city"), MemoryLocality::Mesh);
        assert_eq!(loaded.locality_of("pref.colour"), MemoryLocality::OnDevice);
        assert!(loaded.can_leave_device("fact.city", TrustLevel::Untrusted));
        assert!(!loaded.can_leave_device("pref.colour", TrustLevel::Paired));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn replayed_entries_default_to_on_device() {
        let twin = TwinIdentity::generate();
        let mut s = store_with(&twin);
        s.set_with_locality(
            &twin,
            "fact.city",
            "London",
            false,
            &dev("desktop"),
            MemoryLocality::Mesh,
        )
        .unwrap();
        let journal = s.journal().to_vec();
        let twin_id = s.twin_id().clone();
        let key = twin.public_key_bytes();
        drop(s);
        let (rebuilt, _) = TwinMemoryStore::replay(&journal, &twin_id, key).unwrap();
        // The journal carries no locality tags: after a crash the
        // safe default applies and the entry stays put.
        assert_eq!(rebuilt.locality_of("fact.city"), MemoryLocality::OnDevice);
        assert!(rebuilt.outbound_entries(TrustLevel::Paired).is_empty());
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn two_stores_from_disjoint_keys(
        a_ops: &[(String, String)],
        b_ops: &[(String, String)],
    ) -> (TwinMemoryStore, TwinMemoryStore, TwinIdentity) {
        let twin = TwinIdentity::generate();
        let mut a = TwinMemoryStore::new(&twin);
        for (k, v) in a_ops {
            a.set(&twin, k, v, false, &DeviceId("desktop".into()))
                .unwrap();
        }
        let mut b = TwinMemoryStore::new(&twin);
        for (k, v) in b_ops {
            b.set(&twin, k, v, false, &DeviceId("laptop".into()))
                .unwrap();
        }
        (a, b, twin)
    }

    proptest! {
        /// Convergence: two stores built from disjoint keys, merged
        /// in either order, end up with exactly the same entries.
        /// This is the sync property chaz had to iron out the hard
        /// way — after a merge, both sides must agree.
        #[test]
        fn merge_converges_for_disjoint_keys(
            a_ops in prop::collection::vec(("[a-c]", "[a-z]{1,6}"), 0..4),
            b_ops in prop::collection::vec(("[d-f]", "[a-z]{1,6}"), 0..4),
        ) {
            let a_ops: Vec<(String, String)> = a_ops.into_iter().map(|(k, v)| (format!("key.{k}"), v)).collect();
            let b_ops: Vec<(String, String)> = b_ops.into_iter().map(|(k, v)| (format!("key.{k}"), v)).collect();
            let (a, b, _) = two_stores_from_disjoint_keys(&a_ops, &b_ops);
            let mut a_then_b = a.clone();
            a_then_b.merge(&b, TrustLevel::Paired);
            let mut b_then_a = b.clone();
            b_then_a.merge(&a, TrustLevel::Paired);
            prop_assert_eq!(a_then_b.entries(), b_then_a.entries());
            // Nothing lost: every key from either side is present.
            for k in a.entries().keys().chain(b.entries().keys()) {
                prop_assert!(a_then_b.get(k).is_some());
            }
        }

        /// Merge never silently overwrites: a same-version conflict
        /// keeps the local value and is reported.
        #[test]
        fn merge_never_silently_overwrites(
            a_val in "[a-z]{1,6}",
            b_val in "[a-z]{1,6}",
        ) {
            let twin = TwinIdentity::generate();
            let mut a = TwinMemoryStore::new(&twin);
            a.set(&twin, "pref.tone", &a_val, false, &DeviceId("desktop".into())).unwrap();
            let mut b = TwinMemoryStore::new(&twin);
            b.set(&twin, "pref.tone", &b_val, false, &DeviceId("laptop".into())).unwrap();
            let report = a.merge(&b, TrustLevel::Paired);
            if a_val != b_val {
                prop_assert_eq!(report.conflicts, vec!["pref.tone".to_string()]);
                prop_assert_eq!(&a.get("pref.tone").unwrap().value, &a_val);
            } else {
                prop_assert!(report.conflicts.is_empty());
            }
        }
    }
}
