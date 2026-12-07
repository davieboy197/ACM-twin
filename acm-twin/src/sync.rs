//! Twin Memory sync on Loro, over the iroh transport.
//!
//! Proposal 4. Twin Memory today (`crate::memory`) is a versioned
//! store persisted to a local file and merged in memory — it never
//! travels over a network. This module is the CRDT step: the same
//! signed entries, mirrored into a
//! [Loro](https://github.com/loro-dev/loro) document (`loro` crate,
//! MIT), so two paired devices can exchange updates and converge,
//! with the existing signed-entry trust rules applied on top of
//! whatever the CRDT merged.
//!
//! # Verified Loro API (loro 1.20.0, checked on docs.rs before use)
//!
//! - `loro::LoroDoc::new()`, `doc.get_map(name)` -> `LoroMap`,
//!   `map.insert(key, value)`, `doc.commit()`
//! - `doc.export(ExportMode::all_updates())`,
//!   `doc.export(ExportMode::updates(&version_vector))`,
//!   `doc.export(ExportMode::Snapshot)` -> `LoroResult<Vec<u8>>`
//! - `doc.import(&bytes)` -> `LoroResult<ImportStatus>`; check
//!   `status.pending.is_none()` for missing causal dependencies
//! - `doc.oplog_vv()` -> `VersionVector`
//! - `doc.get_deep_value().to_json_value()` (`loro::ToJson`) to
//!   read the document back as JSON
//!
//! # How entries map onto the CRDT
//!
//! One root map, `"twin-memory"`. Each distinct signed entry gets
//! its OWN slot in that map — the slot key is the JSON array
//! `[memory_key, device_id, version, signature_hex]`, and the slot
//! value is the entry serialised as JSON. A slot key is unique per
//! distinct signed entry, so two devices writing the same memory
//! key at the same version with different values land in two
//! different slots and neither value is lost.
//!
//! That indirection is the whole point of this module, and it
//! exists because `LoroMap` is last-write-wins **per key**: if each
//! memory key were one map slot, a concurrent same-version write
//! would silently overwrite the other side's value inside Loro,
//! and by the time this layer read the document back the loser's
//! value would be gone — the exact silent overwrite the old
//! version-based merge refuses to do. With one slot per signed
//! entry, the CRDT can never silently resolve a conflict: both
//! values survive the import, this layer sees both, applies the
//! old merge rules (highest version wins; same version with a
//! different value is a reported conflict and the local value is
//! kept), and reports it in [`SyncReport::conflicts`].
//!
//! # Trust rules (on top of the CRDT, non-negotiable)
//!
//! After every import, entries are re-derived from the document
//! and filtered in exactly the order `TwinMemoryStore::merge`
//! uses: the Twin id must match this Twin; the signature must
//! verify against this Twin's public key; a private entry from an
//! [`TrustLevel::Untrusted`] peer is dropped. Rejected and dropped
//! entries never reach the visible entries. They DO stay in the
//! CRDT document bytes (Loro has no way to "not store" an imported
//! op, and deleting the slot would stop the entry coming back if
//! trust is later upgraded), so they may be forwarded on the next
//! export — every peer re-applies the same filter, so nothing
//! leaks past the rule. Superseded versions likewise stay in the
//! document; the visible view keeps only the winner per key.
//!
//! # Status: experimental
//!
//! The CRDT logic is tested thoroughly in-process (see the tests
//! in this file), but the live two-device exchange has NOT run:
//! this sandbox blocks UDP entirely and iroh is QUIC-over-UDP, so
//! no live connection can be established here, and the live sync
//! test is gated behind `ACM_NET_LIVE=1` like the transport's own
//! live tests. Until a live exchange runs on a machine where UDP
//! works, the old version-based [`TwinMemoryStore::merge`] remains
//! the default sync path and this module is experimental. Nothing
//! in `memory.rs` was changed.
//!
//! # Wire protocol (`sync_session`)
//!
//! One exchange over a framed channel: the initiator sends its
//! updates first, then receives the peer's; the acceptor receives
//! first, then sends its own. Each side applies what it receives
//! with the trust rules above and returns its [`SyncReport`].
//! `acm-twin` does not depend on `acm-net`, so the channel is a
//! trait ([`FrameTransport`]): the coordinator implements it for
//! `acm_net::FramedChannel` (send maps to `send_frame`, receive
//! maps to `recv_frame`) in the crate that depends on both.
//! Updates are sent as a single frame and must fit in
//! [`MAX_SYNC_FRAME_BYTES`] (1 MiB, mirroring
//! `acm_net::MAX_FRAME_BYTES`); an oversized export is a
//! [`SyncError::UpdateTooLarge`] error, not a silent truncation,
//! and updates are never chunked — a Loro update split across
//! frames could not be imported until reassembled, so the caller
//! must shrink the document (snapshot / GC) instead.
//!
//! # Limits, stated honestly
//!
//! - No live two-device sync has run yet (see above).
//! - Full updates are exported by default (`all_updates`): simple
//!   and idempotent, but the bytes grow with history. Use
//!   [`SyncedMemory::export_updates_since`] with the peer's
//!   version vector for incremental sync once the coordinator
//!   tracks it.
//! - Old versions, rejected entries and dropped-private entries
//!   stay in the document forever; there is no GC yet.
//! - A same-device, same-version, different-value fork (one
//!   device signing two values at one version) lands in two slots
//!   and is reported as a conflict — but only if the signatures
//!   differ, which they do for different values.
//! - The visible view is a projection of the document, not the
//!   document itself: on a same-version conflict the visible
//!   value stays local while the CRDT holds both values, until a
//!   human resolves it by writing a new (higher-version) entry.

use std::collections::BTreeMap;

use acm_core::TrustLevel;
use ed25519_dalek::VerifyingKey;
use loro::{ExportMode, LoroDoc, ToJson, VersionVector};
use thiserror::Error;

use crate::identity::{hex, TwinId, TwinIdentity};
use crate::memory::{MemoryError, SignedMemoryEntry, TwinMemoryStore};

/// The root Loro map holding every synced memory entry.
pub const SYNC_MAP_NAME: &str = "twin-memory";

/// Largest single sync frame, in bytes. Mirrors
/// `acm_net::MAX_FRAME_BYTES` (1 MiB); this crate does not depend
/// on `acm-net`, so the value is repeated here and must stay in
/// sync with it.
pub const MAX_SYNC_FRAME_BYTES: usize = 1 << 20;

/// Errors from Loro-backed sync.
#[derive(Debug, Error)]
pub enum SyncError {
    #[error("loro error: {0}")]
    Loro(#[from] loro::LoroError),
    #[error("loro encode error: {0}")]
    LoroEncode(#[from] loro::LoroEncodeError),
    #[error("twin memory error: {0}")]
    Memory(#[from] MemoryError),
    #[error("could not serialise a memory entry: {0}")]
    Json(#[from] serde_json::Error),
    #[error("sync update is {0} bytes, over the {MAX_SYNC_FRAME_BYTES}-byte frame limit; shrink the document before syncing")]
    UpdateTooLarge(usize),
    #[error("transport error during sync: {0}")]
    Transport(String),
}

/// What one import (or one sync session) did. Every outcome is
/// reported — nothing in a sync is silent. The field names match
/// [`crate::memory::MergeReport`] on purpose: the same outcomes,
/// over a CRDT instead of a plain store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Keys taken from the peer (new, or higher version).
    pub applied: Vec<String>,
    /// Keys where the peer had the same version with a different
    /// value. The local value was kept. This includes conflicts
    /// the CRDT itself would have silently resolved by
    /// last-write-wins — both values survive in the document (one
    /// slot per signed entry), so this layer sees both and
    /// reports the conflict instead.
    pub conflicts: Vec<String>,
    /// Private keys dropped because the peer is untrusted.
    pub dropped_private: Vec<String>,
    /// Keys rejected because the signature did not verify, the
    /// entry belongs to a different Twin, or the entry bytes in
    /// the document were malformed.
    pub rejected: Vec<String>,
    /// True when the import left operations pending on missing
    /// causal dependencies. The visible entries are still
    /// correct for what arrived; fetch the missing ranges (ask
    /// the peer for `export_updates_since` from an older version
    /// vector) and import again.
    pub pending: bool,
}

/// The slot key for one signed entry in the CRDT map: a JSON
/// array of `[memory_key, device_id, version, signature_hex]`.
/// Unique per distinct signed entry — two entries that differ
/// in value have different signatures and therefore different
/// slots, so a concurrent same-version write can never overwrite
/// another in the CRDT.
fn slot_key(entry: &SignedMemoryEntry) -> String {
    serde_json::to_string(&[
        serde_json::Value::String(entry.key.clone()),
        serde_json::Value::String(entry.device_id.0.clone()),
        serde_json::Value::from(entry.version),
        serde_json::Value::String(hex(&entry.signature)),
    ])
    .expect("a four-element JSON array always serialises")
}

/// The memory key a slot belongs to, if the slot key parses.
fn slot_memory_key(slot: &str) -> Option<String> {
    let parsed: Vec<serde_json::Value> = serde_json::from_str(slot).ok()?;
    parsed.first().and_then(|v| v.as_str()).map(str::to_string)
}

/// A framed byte channel a sync session runs over. `acm-twin`
/// does not depend on `acm-net`, so the coordinator implements
/// this for `acm_net::FramedChannel`: `send_frame` maps to
/// `FramedChannel::send_frame`, `recv_frame` to
/// `FramedChannel::recv_frame` (returning `None` on clean EOF).
/// Implementations must enforce the frame-size limit themselves
/// for sends; this module checks the export size before sending.
///
/// `async fn` in this trait is deliberate: the only
/// implementations are the in-crate fake channel (tests) and the
/// coordinator's `FramedChannel` adapter, neither of which needs
/// `Send` / auto-trait bounds on the returned future.
#[allow(async_fn_in_trait)]
pub trait FrameTransport {
    /// Send one frame.
    async fn send_frame(&mut self, bytes: Vec<u8>) -> Result<(), SyncError>;
    /// Receive one frame. `Ok(None)` means the peer closed its
    /// send side without sending a frame.
    async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>, SyncError>;
}

/// Twin Memory synced on Loro.
///
/// Holds a Loro document (the CRDT transport layer) and the
/// visible entries: the trust-filtered, version-rule-resolved
/// projection of that document. The two can disagree on a
/// conflicted key — the document holds both values, the visible
/// view keeps the local one — until a human resolves the conflict
/// by writing a new, higher-version entry.
pub struct SyncedMemory {
    twin_id: TwinId,
    verifying_key_bytes: [u8; 32],
    doc: LoroDoc,
    entries: BTreeMap<String, SignedMemoryEntry>,
}

impl SyncedMemory {
    /// A new, empty synced store for this Twin.
    pub fn new(identity: &TwinIdentity) -> Self {
        Self {
            twin_id: identity.twin_id(),
            verifying_key_bytes: identity.public_key_bytes(),
            doc: LoroDoc::new(),
            entries: BTreeMap::new(),
        }
    }

    /// Build a synced store from a plain [`TwinMemoryStore`],
    /// verifying every entry first. The plain store keeps working
    /// afterwards; this is a copy, not a move.
    pub fn from_store(store: &TwinMemoryStore, identity: &TwinIdentity) -> Result<Self, SyncError> {
        let mut synced = Self::new(identity);
        synced.apply_store(store)?;
        Ok(synced)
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

    /// The visible entries: trust-filtered, version-resolved.
    pub fn entries(&self) -> &BTreeMap<String, SignedMemoryEntry> {
        &self.entries
    }

    /// This document's version vector. Hand it to a peer so it
    /// can export only the updates you have not seen yet (see
    /// [`SyncedMemory::export_updates_since`]).
    pub fn peer_version_vector(&self) -> VersionVector {
        self.doc.oplog_vv()
    }

    fn verifying_key(&self) -> Result<VerifyingKey, SyncError> {
        VerifyingKey::from_bytes(&self.verifying_key_bytes)
            .map_err(|_| SyncError::Memory(MemoryError::BadSignature))
    }

    /// Apply one local signed entry into the CRDT document and
    /// the visible view. The entry must belong to this Twin and
    /// its signature must verify; anything else is rejected and
    /// the document is left untouched.
    pub fn apply_local(&mut self, entry: &SignedMemoryEntry) -> Result<(), SyncError> {
        if entry.twin_id != self.twin_id {
            return Err(SyncError::Memory(MemoryError::WrongTwin));
        }
        entry.verify(&self.verifying_key()?)?;
        let map = self.doc.get_map(SYNC_MAP_NAME);
        map.insert(&slot_key(entry), serde_json::to_string(entry)?)?;
        self.doc.commit();
        // A local write is from this Twin, fully trusted.
        let _ = self.reconcile(std::slice::from_ref(entry), TrustLevel::Paired);
        Ok(())
    }

    /// Apply every entry of a plain [`TwinMemoryStore`] into the
    /// document and the visible view. Entries are verified
    /// first; a bad signature or a different Twin fails the whole
    /// call and nothing is applied.
    pub fn apply_store(&mut self, store: &TwinMemoryStore) -> Result<SyncReport, SyncError> {
        if store.twin_id() != &self.twin_id {
            return Err(SyncError::Memory(MemoryError::WrongTwin));
        }
        let key = self.verifying_key()?;
        for entry in store.entries().values() {
            entry.verify(&key)?;
        }
        let map = self.doc.get_map(SYNC_MAP_NAME);
        for entry in store.entries().values() {
            map.insert(&slot_key(entry), serde_json::to_string(entry)?)?;
        }
        self.doc.commit();
        let (parsed, malformed) = self.parse_doc_entries();
        let mut report = self.reconcile(&parsed, TrustLevel::Paired);
        absorb_malformed(&mut report, malformed);
        Ok(report)
    }

    /// Export every update in this document, for sending over a
    /// [`FrameTransport`]. Idempotent: importing the same bytes
    /// twice is a no-op in Loro. Fails with
    /// [`SyncError::UpdateTooLarge`] when the bytes would not fit
    /// in one frame — the caller must shrink the document, not
    /// split the bytes.
    pub fn export_pending_updates(&self) -> Result<Vec<u8>, SyncError> {
        let bytes = self.doc.export(ExportMode::all_updates())?;
        check_frame_size(&bytes)?;
        Ok(bytes)
    }

    /// Export only the updates the peer has not seen, given the
    /// peer's version vector (see
    /// [`SyncedMemory::peer_version_vector`]).
    pub fn export_updates_since(&self, peer_vv: &VersionVector) -> Result<Vec<u8>, SyncError> {
        let bytes = self.doc.export(ExportMode::updates(peer_vv))?;
        check_frame_size(&bytes)?;
        Ok(bytes)
    }

    /// Export a full snapshot of the document: everything a new
    /// peer needs, in one frame. Same size limit as the update
    /// exports.
    pub fn export_snapshot(&self) -> Result<Vec<u8>, SyncError> {
        let bytes = self.doc.export(ExportMode::Snapshot)?;
        check_frame_size(&bytes)?;
        Ok(bytes)
    }

    /// Import updates received from a peer, then re-derive the
    /// visible entries under the trust rules. `peer_trust` is how
    /// much this side trusts the peer the bytes came from: an
    /// untrusted peer's private entries are dropped, not read
    /// and not stored in the visible view.
    pub fn apply_remote_updates(
        &mut self,
        bytes: &[u8],
        peer_trust: TrustLevel,
    ) -> Result<SyncReport, SyncError> {
        let status = self.doc.import(bytes)?;
        let (parsed, malformed) = self.parse_doc_entries();
        let mut report = self.reconcile(&parsed, peer_trust);
        absorb_malformed(&mut report, malformed);
        report.pending = status.pending.is_some();
        Ok(report)
    }

    /// Run one sync exchange over a framed channel: send our
    /// updates, receive the peer's, apply them. The initiator
    /// sends first; the acceptor receives first — both sides
    /// must agree on who initiates, or both will wait on receive
    /// forever. Returns this side's report for what the peer
    /// sent. Untested live: no connection can be established in
    /// this sandbox (UDP is blocked, iroh is QUIC-over-UDP), so
    /// this is exercised here only over an in-memory fake channel
    /// in the tests below; run it for real with `ACM_NET_LIVE=1`
    /// on a machine where UDP works.
    pub async fn sync_session<T: FrameTransport>(
        &mut self,
        channel: &mut T,
        peer_trust: TrustLevel,
        initiator: bool,
    ) -> Result<SyncReport, SyncError> {
        if initiator {
            let ours = self.export_pending_updates()?;
            channel.send_frame(ours).await?;
            let theirs = channel.recv_frame().await?.ok_or_else(|| {
                SyncError::Transport("peer closed the channel without sending updates".to_string())
            })?;
            self.apply_remote_updates(&theirs, peer_trust)
        } else {
            let theirs = channel.recv_frame().await?.ok_or_else(|| {
                SyncError::Transport("peer closed the channel without sending updates".to_string())
            })?;
            let report = self.apply_remote_updates(&theirs, peer_trust)?;
            let ours = self.export_pending_updates()?;
            channel.send_frame(ours).await?;
            Ok(report)
        }
    }

    /// Read every entry currently in the CRDT document, plus the
    /// memory keys of slots whose bytes were malformed (not valid
    /// entry JSON). Malformed slots are reported, never applied.
    fn parse_doc_entries(&self) -> (Vec<SignedMemoryEntry>, Vec<String>) {
        let mut entries = Vec::new();
        let mut malformed = Vec::new();
        let deep = self.doc.get_deep_value().to_json_value();
        let Some(map) = deep.get(SYNC_MAP_NAME).and_then(|v| v.as_object()) else {
            return (entries, malformed);
        };
        for (slot, value) in map {
            let key = slot_memory_key(slot);
            let Some(text) = value.as_str() else {
                if let Some(k) = key {
                    malformed.push(k);
                }
                continue;
            };
            match serde_json::from_str::<SignedMemoryEntry>(text) {
                Ok(entry) => entries.push(entry),
                Err(_) => {
                    if let Some(k) = key {
                        malformed.push(k);
                    }
                }
            }
        }
        (entries, malformed)
    }

    /// Resolve parsed document entries into the visible view,
    /// with the old `TwinMemoryStore::merge` rules: verify the
    /// signature first, reject other Twins, drop private entries
    /// from untrusted peers, then highest version wins and a
    /// same-version different-value is a reported conflict with
    /// the local value kept. Candidates are grouped per memory
    /// key, so two remote values for one key at one version are
    /// both seen here — the CRDT kept both in separate slots —
    /// and the tie is reported instead of silently resolved.
    fn reconcile(
        &mut self,
        candidates: &[SignedMemoryEntry],
        peer_trust: TrustLevel,
    ) -> SyncReport {
        let mut report = SyncReport::default();
        let key = match self.verifying_key() {
            Ok(k) => k,
            Err(_) => {
                report.rejected = candidates.iter().map(|e| e.key.clone()).collect();
                tidy_report(&mut report);
                return report;
            }
        };
        let mut by_key: BTreeMap<&str, Vec<&SignedMemoryEntry>> = BTreeMap::new();
        for entry in candidates {
            by_key.entry(entry.key.as_str()).or_default().push(entry);
        }
        for (mem_key, group) in by_key {
            let mut survivors: Vec<&SignedMemoryEntry> = Vec::new();
            for entry in group {
                if entry.twin_id != self.twin_id {
                    report.rejected.push(mem_key.to_string());
                    continue;
                }
                if entry.verify(&key).is_err() {
                    report.rejected.push(mem_key.to_string());
                    continue;
                }
                if entry.private && peer_trust == TrustLevel::Untrusted {
                    report.dropped_private.push(mem_key.to_string());
                    continue;
                }
                survivors.push(entry);
            }
            if survivors.is_empty() {
                continue;
            }
            // Highest version first; ties broken deterministically
            // (device, then value, then signature) so both sides
            // pick the same winner when they see the same set.
            survivors.sort_by(|a, b| {
                b.version
                    .cmp(&a.version)
                    .then_with(|| a.device_id.0.cmp(&b.device_id.0))
                    .then_with(|| a.value.cmp(&b.value))
                    .then_with(|| a.signature.cmp(&b.signature))
            });
            survivors.dedup();
            let best = survivors[0];
            // The highest version among the survivors, and the
            // distinct values at that version. A conflict is any
            // same-version, different-value pair this layer can
            // see — whether the tie is between two remote values
            // or between a remote value and the local one. Note
            // the local comparison is against ALL survivors at
            // the local version, not just the deterministic
            // winner: when the winner happens to be the local
            // value, the losing remote value is still a conflict
            // the CRDT would otherwise have hidden.
            let max_version = survivors
                .iter()
                .map(|e| e.version)
                .max()
                .expect("survivors is non-empty");
            let top_values: Vec<&str> = survivors
                .iter()
                .filter(|e| e.version == max_version)
                .map(|e| e.value.as_str())
                .collect();
            let top_conflict = top_values.iter().any(|v| *v != top_values[0]);
            match self.entries.get(mem_key) {
                None => {
                    if top_conflict {
                        report.conflicts.push(mem_key.to_string());
                    }
                    self.entries.insert(mem_key.to_string(), (*best).clone());
                    report.applied.push(mem_key.to_string());
                }
                Some(local) if max_version > local.version => {
                    if top_conflict {
                        report.conflicts.push(mem_key.to_string());
                    }
                    self.entries.insert(mem_key.to_string(), (*best).clone());
                    report.applied.push(mem_key.to_string());
                }
                Some(local)
                    if max_version == local.version
                        && top_values.iter().any(|v| *v != local.value.as_str()) =>
                {
                    report.conflicts.push(mem_key.to_string());
                }
                _ => {}
            }
        }
        tidy_report(&mut report);
        report
    }
}

fn check_frame_size(bytes: &[u8]) -> Result<(), SyncError> {
    if bytes.len() > MAX_SYNC_FRAME_BYTES {
        return Err(SyncError::UpdateTooLarge(bytes.len()));
    }
    Ok(())
}

fn absorb_malformed(report: &mut SyncReport, malformed: Vec<String>) {
    for key in malformed {
        if !report.rejected.contains(&key) {
            report.rejected.push(key);
        }
    }
    tidy_report(report);
}

fn tidy_report(report: &mut SyncReport) {
    report.applied.sort();
    report.applied.dedup();
    report.conflicts.sort();
    report.conflicts.dedup();
    report.dropped_private.sort();
    report.dropped_private.dedup();
    report.rejected.sort();
    report.rejected.dedup();
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::DeviceId;
    use std::collections::VecDeque;
    use std::future::Future;
    use std::rc::Rc;
    use std::task::{Context, Poll, Waker};

    fn dev(name: &str) -> DeviceId {
        DeviceId(name.into())
    }

    fn store_with(twin: &TwinIdentity) -> TwinMemoryStore {
        TwinMemoryStore::new(twin)
    }

    /// Insert an entry's JSON straight into a doc's map,
    /// bypassing `apply_local` — how a malicious or foreign peer's
    /// bytes arrive: the CRDT accepts the bytes, the trust layer
    /// must reject them afterwards.
    fn smuggle(doc: &LoroDoc, entry: &SignedMemoryEntry) {
        let map = doc.get_map(SYNC_MAP_NAME);
        let json = serde_json::to_string(entry).unwrap();
        map.insert(&slot_key(entry), json.as_str()).unwrap();
        doc.commit();
    }

    #[test]
    fn local_apply_and_round_trip_between_two_docs() {
        let twin = TwinIdentity::generate();
        let mut a_store = store_with(&twin);
        a_store
            .set(&twin, "pref.colour", "blue", false, &dev("desktop"))
            .unwrap();
        let mut a = SyncedMemory::from_store(&a_store, &twin).unwrap();
        assert_eq!(a.get("pref.colour").unwrap().value, "blue");

        let mut b = SyncedMemory::new(&twin);
        let bytes = a.export_pending_updates().unwrap();
        assert!(!bytes.is_empty());
        assert!(bytes.len() < MAX_SYNC_FRAME_BYTES);
        let report = b.apply_remote_updates(&bytes, TrustLevel::Paired).unwrap();
        assert_eq!(report.applied, vec!["pref.colour".to_string()]);
        assert!(report.conflicts.is_empty());
        assert!(report.rejected.is_empty());
        assert!(!report.pending);
        assert_eq!(b.get("pref.colour").unwrap().value, "blue");

        // B writes a newer version; A imports it and converges.
        let mut b_store = store_with(&twin);
        b_store
            .set(&twin, "pref.colour", "blue", false, &dev("laptop"))
            .unwrap();
        b_store
            .set(&twin, "pref.colour", "green", false, &dev("laptop"))
            .unwrap();
        let report = b.apply_store(&b_store).unwrap();
        assert_eq!(b.get("pref.colour").unwrap().value, "green");
        assert_eq!(b.get("pref.colour").unwrap().version, 2);
        let _ = report;
        let bytes = b.export_pending_updates().unwrap();
        let report = a.apply_remote_updates(&bytes, TrustLevel::Paired).unwrap();
        assert_eq!(report.applied, vec!["pref.colour".to_string()]);
        assert_eq!(a.get("pref.colour").unwrap().value, "green");
        assert_eq!(a.entries(), b.entries());
    }

    #[test]
    fn incremental_export_since_peer_version_vector() {
        let twin = TwinIdentity::generate();
        let mut a_store = store_with(&twin);
        a_store
            .set(&twin, "fact.city", "Hometown", false, &dev("desktop"))
            .unwrap();
        let mut a = SyncedMemory::from_store(&a_store, &twin).unwrap();
        let mut b = SyncedMemory::new(&twin);
        let bytes = a.export_pending_updates().unwrap();
        b.apply_remote_updates(&bytes, TrustLevel::Paired).unwrap();
        assert_eq!(b.get("fact.city").unwrap().value, "Hometown");

        // A writes one more entry; export only the delta since
        // the version vector B had already seen.
        let vv_before = a.peer_version_vector();
        a_store
            .set(&twin, "pref.tone", "warm", false, &dev("desktop"))
            .unwrap();
        a.apply_store(&a_store).unwrap();
        let delta = a.export_updates_since(&vv_before).unwrap();
        assert!(!delta.is_empty());
        // A delta is causal: it can only be applied by a peer
        // that already holds everything in `vv_before`. A fresh
        // doc reports it pending and applies nothing — that is
        // correct Loro behaviour, not a loss.
        let mut fresh = SyncedMemory::new(&twin);
        let report = fresh
            .apply_remote_updates(&delta, TrustLevel::Paired)
            .unwrap();
        assert!(report.pending);
        assert!(report.applied.is_empty());
        assert!(fresh.get("pref.tone").is_none());
        // C already holds the base state, so the delta applies.
        let mut c = SyncedMemory::new(&twin);
        c.apply_remote_updates(&bytes, TrustLevel::Paired).unwrap();
        let report = c.apply_remote_updates(&delta, TrustLevel::Paired).unwrap();
        assert!(!report.pending);
        assert_eq!(report.applied, vec!["pref.tone".to_string()]);
        assert!(c.get("fact.city").is_some());
        assert_eq!(c.get("pref.tone").unwrap().value, "warm");
    }

    #[test]
    fn tampered_entry_rejected_after_import() {
        let twin = TwinIdentity::generate();
        let mut store = store_with(&twin);
        let mut entry = store
            .set(&twin, "pref.colour", "blue", false, &dev("desktop"))
            .unwrap()
            .clone();
        entry.value = "red".to_string(); // tampered after signing
        let rogue = LoroDoc::new();
        smuggle(&rogue, &entry);
        let bytes = rogue.export(ExportMode::all_updates()).unwrap();

        let mut good = SyncedMemory::new(&twin);
        let report = good
            .apply_remote_updates(&bytes, TrustLevel::Paired)
            .unwrap();
        assert_eq!(report.rejected, vec!["pref.colour".to_string()]);
        assert!(report.applied.is_empty());
        assert!(good.get("pref.colour").is_none());
    }

    #[test]
    fn other_twin_entries_rejected() {
        let twin = TwinIdentity::generate();
        let other_twin = TwinIdentity::generate();
        let mut other_store = store_with(&other_twin);
        other_store
            .set(&other_twin, "fact.city", "Hometown", false, &dev("laptop"))
            .unwrap();
        let mut rogue = SyncedMemory::new(&other_twin);
        rogue.apply_store(&other_store).unwrap();
        let bytes = rogue.export_pending_updates().unwrap();

        let mut good = SyncedMemory::new(&twin);
        let report = good
            .apply_remote_updates(&bytes, TrustLevel::Paired)
            .unwrap();
        assert_eq!(report.rejected, vec!["fact.city".to_string()]);
        assert!(good.get("fact.city").is_none());
        // And a local apply of a foreign entry is refused outright.
        let foreign = other_store.get("fact.city").unwrap().clone();
        assert!(matches!(
            good.apply_local(&foreign),
            Err(SyncError::Memory(MemoryError::WrongTwin))
        ));
    }

    #[test]
    fn private_entries_dropped_from_untrusted_peer() {
        let twin = TwinIdentity::generate();
        let mut store = store_with(&twin);
        store
            .set(&twin, "secret.pin", "1234", true, &dev("laptop"))
            .unwrap();
        store
            .set(&twin, "fact.city", "Hometown", false, &dev("laptop"))
            .unwrap();
        let sender = SyncedMemory::from_store(&store, &twin).unwrap();
        let bytes = sender.export_pending_updates().unwrap();

        let mut stranger = SyncedMemory::new(&twin);
        let report = stranger
            .apply_remote_updates(&bytes, TrustLevel::Untrusted)
            .unwrap();
        assert_eq!(report.dropped_private, vec!["secret.pin".to_string()]);
        assert!(stranger.get("secret.pin").is_none());
        assert_eq!(stranger.get("fact.city").unwrap().value, "Hometown");

        // The same bytes from a paired peer: the private entry lands.
        let mut paired = SyncedMemory::new(&twin);
        let report = paired
            .apply_remote_updates(&bytes, TrustLevel::Paired)
            .unwrap();
        assert!(report.dropped_private.is_empty());
        assert_eq!(paired.get("secret.pin").unwrap().value, "1234");
    }

    #[test]
    fn same_version_conflict_reported_not_silently_resolved() {
        let twin = TwinIdentity::generate();
        // Two devices, same Twin, same key at version 1, different
        // values. A plain LWW map would keep one and lose the
        // other silently; the per-entry slots must keep both.
        let mut a_store = store_with(&twin);
        a_store
            .set(&twin, "pref.tone", "warm", false, &dev("desktop"))
            .unwrap();
        let mut b_store = store_with(&twin);
        b_store
            .set(&twin, "pref.tone", "direct", false, &dev("laptop"))
            .unwrap();
        let mut a = SyncedMemory::from_store(&a_store, &twin).unwrap();
        let mut b = SyncedMemory::from_store(&b_store, &twin).unwrap();

        let a_bytes = a.export_pending_updates().unwrap();
        let report = b
            .apply_remote_updates(&a_bytes, TrustLevel::Paired)
            .unwrap();
        assert_eq!(report.conflicts, vec!["pref.tone".to_string()]);
        assert!(report.applied.is_empty());
        // B keeps its own value.
        assert_eq!(b.get("pref.tone").unwrap().value, "direct");
        // ...but both signed values are still in B's document.
        let (parsed, _) = b.parse_doc_entries();
        let values: Vec<&str> = parsed
            .iter()
            .filter(|e| e.key == "pref.tone")
            .map(|e| e.value.as_str())
            .collect();
        assert!(values.contains(&"warm"));
        assert!(values.contains(&"direct"));

        // The other direction reports the conflict too, and A
        // keeps its own value.
        let b_bytes = b.export_pending_updates().unwrap();
        let report = a
            .apply_remote_updates(&b_bytes, TrustLevel::Paired)
            .unwrap();
        assert_eq!(report.conflicts, vec!["pref.tone".to_string()]);
        assert_eq!(a.get("pref.tone").unwrap().value, "warm");

        // A human resolves it by writing version 2; that wins on
        // both sides with no conflict.
        a_store
            .set(&twin, "pref.tone", "warm", false, &dev("desktop"))
            .unwrap();
        a.apply_store(&a_store).unwrap();
        let a_bytes = a.export_pending_updates().unwrap();
        let report = b
            .apply_remote_updates(&a_bytes, TrustLevel::Paired)
            .unwrap();
        assert!(report.conflicts.is_empty());
        assert_eq!(report.applied, vec!["pref.tone".to_string()]);
        assert_eq!(b.get("pref.tone").unwrap().value, "warm");
        assert_eq!(b.get("pref.tone").unwrap().version, 2);
    }

    #[test]
    fn two_remote_values_for_one_key_both_reported() {
        // Neither side holds the key locally; two peers wrote it
        // at the same version with different values. The import
        // must report the conflict and apply one deterministically.
        let twin = TwinIdentity::generate();
        let mut a_store = store_with(&twin);
        a_store
            .set(&twin, "pref.tone", "warm", false, &dev("desktop"))
            .unwrap();
        let mut b_store = store_with(&twin);
        b_store
            .set(&twin, "pref.tone", "direct", false, &dev("laptop"))
            .unwrap();
        let a = SyncedMemory::from_store(&a_store, &twin).unwrap();
        let b = SyncedMemory::from_store(&b_store, &twin).unwrap();
        // Merge both docs into a fresh third doc via two imports.
        let mut c = SyncedMemory::new(&twin);
        c.apply_remote_updates(&a.export_pending_updates().unwrap(), TrustLevel::Paired)
            .unwrap();
        let report = c
            .apply_remote_updates(&b.export_pending_updates().unwrap(), TrustLevel::Paired)
            .unwrap();
        assert_eq!(report.conflicts, vec!["pref.tone".to_string()]);
        // Deterministic winner: lowest device id first ("desktop").
        assert_eq!(c.get("pref.tone").unwrap().value, "warm");
    }

    #[test]
    fn fallback_version_merge_still_works() {
        // The old path is untouched by this module: plain stores
        // still merge with the version rules, conflicts reported.
        let twin = TwinIdentity::generate();
        let mut a = store_with(&twin);
        a.set(&twin, "fact.city", "Hometown", false, &dev("desktop"))
            .unwrap();
        let mut b = store_with(&twin);
        b.set(&twin, "fact.city", "Hometown", false, &dev("laptop"))
            .unwrap();
        b.set(&twin, "fact.city", "Edinburgh", false, &dev("laptop"))
            .unwrap();
        let report = a.merge(&b, TrustLevel::Paired);
        assert!(report.conflicts.is_empty());
        assert_eq!(a.get("fact.city").unwrap().value, "Edinburgh");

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
    fn oversized_update_is_a_clear_error_not_a_truncation() {
        let twin = TwinIdentity::generate();
        let mut store = store_with(&twin);
        store
            .set(&twin, "fact.city", "Hometown", false, &dev("desktop"))
            .unwrap();
        let mut small = SyncedMemory::from_store(&store, &twin).unwrap();
        let bytes = small.export_pending_updates().unwrap();
        assert!(bytes.len() < MAX_SYNC_FRAME_BYTES);

        // One entry over the frame limit on its own. The value
        // is pseudo-random hex, not a repeated character: Loro's
        // encoding compresses repeated bytes well, so a run of
        // one repeated byte would fit and would not test the
        // limit at all.
        let big_value = incompressible_string(3 * MAX_SYNC_FRAME_BYTES);
        store
            .set(&twin, "note.big", &big_value, false, &dev("desktop"))
            .unwrap();
        small.apply_store(&store).unwrap();
        let err = small.export_pending_updates().unwrap_err();
        assert!(
            matches!(err, SyncError::UpdateTooLarge(n) if n > MAX_SYNC_FRAME_BYTES),
            "wrong error: {err:?}"
        );
        let snapshot_err = small.export_snapshot().unwrap_err();
        assert!(matches!(snapshot_err, SyncError::UpdateTooLarge(_)));
    }

    // --- sync_session over an in-memory fake channel ---

    /// An in-memory pair of channels: what A sends, B receives.
    /// Async, but never actually blocks — `recv_frame` pends
    /// while its inbox is empty and the tiny executor below
    /// re-polls until the other side sends.
    #[derive(Clone)]
    struct FakeChannel {
        inbox: Rc<std::cell::RefCell<VecDeque<Vec<u8>>>>,
        peer_inbox: Rc<std::cell::RefCell<VecDeque<Vec<u8>>>>,
    }

    fn fake_pair() -> (FakeChannel, FakeChannel) {
        let a = Rc::new(std::cell::RefCell::new(VecDeque::new()));
        let b = Rc::new(std::cell::RefCell::new(VecDeque::new()));
        (
            FakeChannel {
                inbox: Rc::clone(&a),
                peer_inbox: Rc::clone(&b),
            },
            FakeChannel {
                inbox: b,
                peer_inbox: a,
            },
        )
    }

    impl FrameTransport for FakeChannel {
        async fn send_frame(&mut self, bytes: Vec<u8>) -> Result<(), SyncError> {
            self.peer_inbox.borrow_mut().push_back(bytes);
            Ok(())
        }

        async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>, SyncError> {
            std::future::poll_fn(|_| {
                if let Some(bytes) = self.inbox.borrow_mut().pop_front() {
                    Poll::Ready(Ok(Some(bytes)))
                } else {
                    Poll::Pending
                }
            })
            .await
        }
    }

    /// Poll two futures alternately until both complete. Both
    /// futures only ever pend waiting for the other side's fake
    /// channel, so re-polling in a loop makes progress without a
    /// real executor or runtime.
    fn block_on_two<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
        let mut a = Box::pin(a);
        let mut b = Box::pin(b);
        let mut cx = Context::from_waker(Waker::noop());
        let mut a_out = None;
        let mut b_out = None;
        for _ in 0..10_000 {
            if a_out.is_none() {
                if let Poll::Ready(v) = a.as_mut().poll(&mut cx) {
                    a_out = Some(v);
                }
            }
            if b_out.is_none() {
                if let Poll::Ready(v) = b.as_mut().poll(&mut cx) {
                    b_out = Some(v);
                }
            }
            if a_out.is_some() && b_out.is_some() {
                break;
            }
        }
        (
            a_out.expect("initiator future never completed"),
            b_out.expect("acceptor future never completed"),
        )
    }

    #[test]
    fn sync_session_exchanges_over_fake_channel() {
        let twin = TwinIdentity::generate();
        let mut a_store = store_with(&twin);
        a_store
            .set(&twin, "fact.city", "Hometown", false, &dev("desktop"))
            .unwrap();
        let mut b_store = store_with(&twin);
        b_store
            .set(&twin, "pref.tone", "warm", false, &dev("laptop"))
            .unwrap();
        let mut a = SyncedMemory::from_store(&a_store, &twin).unwrap();
        let mut b = SyncedMemory::from_store(&b_store, &twin).unwrap();
        let (mut cha, mut chb) = fake_pair();

        let (a_report, b_report) = block_on_two(
            a.sync_session(&mut cha, TrustLevel::Paired, true),
            b.sync_session(&mut chb, TrustLevel::Paired, false),
        );
        let a_report = a_report.unwrap();
        let b_report = b_report.unwrap();
        assert_eq!(a_report.applied, vec!["pref.tone".to_string()]);
        assert_eq!(b_report.applied, vec!["fact.city".to_string()]);
        assert_eq!(a.get("fact.city").unwrap().value, "Hometown");
        assert_eq!(a.get("pref.tone").unwrap().value, "warm");
        assert_eq!(b.get("fact.city").unwrap().value, "Hometown");
        assert_eq!(b.get("pref.tone").unwrap().value, "warm");
        assert_eq!(a.entries(), b.entries());
    }

    #[test]
    fn sync_session_errors_when_peer_closes_without_sending() {
        let twin = TwinIdentity::generate();
        let mut a = SyncedMemory::new(&twin);
        // A channel that reports EOF at once.
        struct EofChannel;
        impl FrameTransport for EofChannel {
            async fn send_frame(&mut self, _bytes: Vec<u8>) -> Result<(), SyncError> {
                Ok(())
            }
            async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>, SyncError> {
                Ok(None)
            }
        }
        let mut eof = EofChannel;
        let err = block_on_two(
            async { Ok::<(), SyncError>(()) },
            a.sync_session(&mut eof, TrustLevel::Paired, false),
        )
        .1
        .unwrap_err();
        assert!(
            matches!(err, SyncError::Transport(_)),
            "wrong error: {err:?}"
        );
    }

    /// Pseudo-random hex of at least `len` chars. Incompressible
    /// by construction, unlike a repeated character.
    fn incompressible_string(len: usize) -> String {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut out = String::with_capacity(len);
        while out.len() < len {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            out.push_str(&format!("{state:016x}"));
        }
        out.truncate(len);
        out
    }
}
