//! Memory summarisation: compress a finished assistant turn into a
//! signed Twin Memory entry (the claude-mem pattern).
//!
//! The problem, from the Twin's point of view: the assistant's
//! conversation history and `MemoryStore` live in one process on
//! one device. When the device dies, or the user moves to another
//! device, the record of what was said — and what was learned
//! about the user — does not travel. Twin Memory already solves
//! the travelling part for keyed entries; this module is the
//! bridge from a finished turn to one of those entries.
//!
//! What happens after a turn finishes:
//! 1. The turn (user message + answer) is compressed
//!    deterministically into a [`TurnSummary`]: a short summary
//!    plus key facts. The summarisation is LocalBackend-style —
//!    first sentence, cue-word fact extraction — no model
//!    download, no cloud, no new dependency.
//! 2. The summary is written into a one-entry delta
//!    [`TwinMemoryStore`], signed by the Twin, and that delta is
//!    merged into the caller's store with
//!    [`TwinMemoryStore::merge`]. The merge path is the point:
//!    the entry is signature-checked, a same-version different
//!    value is reported as a conflict (never silently
//!    overwritten), a private entry from an untrusted peer is
//!    dropped, and an entry from a different Twin is rejected.
//!    This module never signs anything itself — signing and
//!    verification are [`TwinMemoryStore`]'s job, reused here.
//!
//! Rules and limits, stated plainly:
//! - Empty turns produce no entry. A turn with no content (both
//!   the user message and the answer blank after trimming) has
//!   nothing to remember; writing a signed entry that says
//!   nothing would add version churn and noise. [`summarise_turn`]
//!   returns `None` for such a turn, and [`TurnSummariser::record`]
//!   returns `Ok(None)`.
//! - One entry per turn, keyed `turn.summary.<task_id>`. The
//!   `task_id` is sanitised (anything outside
//!   `[A-Za-z0-9._-]` becomes `-`) so the key cannot smuggle
//!   separators into the signed payload. Reusing a `task_id`
//!   for a different turn does not overwrite the first summary:
//!   both summaries are version 1, so the merge reports a
//!   conflict and keeps the local value. Use a fresh `task_id`
//!   per turn.
//! - A summary failure never fails the turn. The answer was
//!   already produced and stored in the conversation and the
//!   assistant's memory; failing the turn after that would
//!   pretend it never happened. [`TurnSummariser::record`]
//!   returns its error to a direct caller, and the assistant
//!   wire-in records it on the summariser (`last_error`) while
//!   the turn stands.
//! - A signature proves the Twin signed the summary. It does
//!   not prove the summary is true, and it does not prove the
//!   writer should be trusted. Trust comes from pairing, as
//!   everywhere else in the Twin.
//! - This is not a full memory system: no embeddings, no
//!   retrieval, no cross-device transport. The entry travels
//!   wherever Twin Memory travels; the transport is someone
//!   else's job.

use acm_core::device::{DeviceId, TrustLevel};
use acm_twin::memory::{MemoryError, MergeReport, TwinMemoryStore};
use acm_twin::TwinIdentity;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors from turn summarisation.
#[derive(Debug, Error)]
pub enum SummariseError {
    #[error("summary entry failed signature verification")]
    BadSignature,
    #[error("summary belongs to a different Twin")]
    WrongTwin,
    #[error("could not serialise the turn summary: {0}")]
    Serialize(String),
    #[error("twin memory error: {0}")]
    Memory(#[from] MemoryError),
}

/// The compressed form of one assistant turn: a short summary
/// plus the key facts it established about the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSummary {
    pub task_id: String,
    pub summary: String,
    pub facts: Vec<String>,
}

impl TurnSummary {
    /// The Twin Memory key for this summary. One entry per turn.
    pub fn key(&self) -> String {
        summary_key(&self.task_id)
    }

    /// The value stored in Twin Memory: the summary and its
    /// facts as JSON, so a reader on another device can parse
    /// it without knowing how it was built.
    pub fn to_value(&self) -> Result<String, SummariseError> {
        serde_json::to_string(self).map_err(|e| SummariseError::Serialize(e.to_string()))
    }
}

/// The Twin Memory key for a turn's summary, from its `task_id`.
/// Anything outside `[A-Za-z0-9._-]` becomes `-`, so the key
/// cannot smuggle separators into the signed payload.
pub fn summary_key(task_id: &str) -> String {
    let safe: String = task_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let safe = if safe.trim_matches('-').is_empty() {
        "unknown".to_string()
    } else {
        safe
    };
    format!("turn.summary.{safe}")
}

/// First sentence of `text`, LocalBackend-style: split on
/// `.`, `!`, `?` and take the first chunk, capped at 24 words
/// and 200 characters. Deterministic, no model.
fn first_sentence(text: &str) -> String {
    let first = text.split(['.', '!', '?']).next().unwrap_or(text).trim();
    let words: Vec<&str> = first.split_whitespace().take(24).collect();
    let mut out = words.join(" ");
    if out.len() > 200 {
        out.truncate(200);
    }
    out.trim().to_string()
}

/// Sentences from the exchange that look like facts about the
/// user: they contain a cue word — a stated preference, a name,
/// where someone lives or works, or something to remember.
/// Capped at 5, in order, deduplicated. Deterministic.
fn extract_facts(user_message: &str, answer: &str) -> Vec<String> {
    const CUES: [&str; 8] = [
        "favourite",
        "favorite",
        "prefer",
        "my name is",
        "i am",
        "i live",
        "i work",
        "remember",
    ];
    let exchange = format!("{user_message}\n{answer}");
    let mut facts = Vec::new();
    for sentence in exchange.split(['.', '!', '?']) {
        let trimmed = sentence.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        if !CUES.iter().any(|cue| lower.contains(cue)) {
            continue;
        }
        let mut fact: String = trimmed.chars().take(160).collect();
        fact = fact.trim().to_string();
        if !fact.is_empty() && !facts.contains(&fact) {
            facts.push(fact);
        }
        if facts.len() >= 5 {
            break;
        }
    }
    facts
}

/// Compress one finished turn into a [`TurnSummary`].
///
/// Returns `None` when the turn has no content — both the user
/// message and the answer blank after trimming. An empty turn
/// produces no Twin Memory entry (see the module docs).
pub fn summarise_turn(task_id: &str, user_message: &str, answer: &str) -> Option<TurnSummary> {
    if user_message.trim().is_empty() && answer.trim().is_empty() {
        return None;
    }
    // The summary is the answer's first sentence; if the answer
    // is empty, the user's message is all there is to summarise.
    let summary = if answer.trim().is_empty() {
        first_sentence(user_message)
    } else {
        first_sentence(answer)
    };
    Some(TurnSummary {
        task_id: task_id.to_string(),
        summary,
        facts: extract_facts(user_message, answer),
    })
}

/// Load past turn summaries out of a Twin Memory store, ranked
/// by relevance to `query` — the cross-session memory read side.
///
/// Every `turn.summary.*` entry is parsed back into a
/// [`TurnSummary`]; entries that do not parse are skipped, so one
/// damaged entry cannot break recall. Ranking is deliberately
/// simple keyword overlap (shared words longer than 2 letters
/// between the query and the summary + facts), best first, capped
/// at `limit`. No embeddings, no model: recall works with no
/// model installed, which is the point — memory is the Twin's,
/// not the model's.
///
/// A summary is only as true as the turn it came from, and a
/// signature only proves the Twin signed it. The caller shows
/// recalled summaries as "what I remember", never as verified
/// fact.
pub fn load_past_summaries(store: &TwinMemoryStore, query: &str, limit: usize) -> Vec<TurnSummary> {
    if limit == 0 {
        return Vec::new();
    }
    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() > 2)
        .collect();
    let mut scored: Vec<(usize, TurnSummary)> = Vec::new();
    for (key, entry) in store.entries() {
        if !key.starts_with("turn.summary.") {
            continue;
        }
        let Ok(summary) = serde_json::from_str::<TurnSummary>(&entry.value) else {
            continue;
        };
        let haystack = format!("{} {}", summary.summary, summary.facts.join(" ")).to_lowercase();
        let score = words
            .iter()
            .filter(|w| haystack.contains(w.as_str()))
            .count();
        // With no query words (or a query of only short words),
        // every summary scores 0 and ties keep store (key) order.
        scored.push((score, summary));
    }
    // Best score first; ties keep store order (sort_by_key is stable).
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.truncate(limit);
    scored.into_iter().map(|(_, s)| s).collect()
}

/// Render recalled summaries as a context block for the model
/// prompt — and for the user to see what the assistant is
/// remembering. Empty when there is nothing to remember.
pub fn past_context_block(summaries: &[TurnSummary]) -> String {
    if summaries.is_empty() {
        return String::new();
    }
    let mut out = String::from("Things I remember from earlier conversations:\n");
    for s in summaries {
        out.push_str(&format!("- {}\n", s.summary));
        for fact in &s.facts {
            out.push_str(&format!("  - {fact}\n"));
        }
    }
    out.trim_end().to_string()
}

/// Records finished turns as signed Twin Memory entries.
///
/// Built once per assistant (or per session) and handed to the
/// summarised turn path. The caller owns the identity and the
/// store; this only borrows them for the duration of a record.
pub struct TurnSummariser<'a> {
    identity: &'a TwinIdentity,
    store: &'a mut TwinMemoryStore,
    device_id: DeviceId,
    private: bool,
    peer_trust: TrustLevel,
    last_report: Option<MergeReport>,
    last_error: Option<SummariseError>,
}

impl<'a> TurnSummariser<'a> {
    /// A summariser for `identity`'s store, writing entries as
    /// `device_id`.
    ///
    /// `private` marks the summary entries private: they never
    /// sync to an untrusted peer. `peer_trust` is how much the
    /// merge trusts the source of the summary — `Paired` for a
    /// summary this device built itself, `Untrusted` when the
    /// summary arrived from a device that has not been paired.
    pub fn new(
        identity: &'a TwinIdentity,
        store: &'a mut TwinMemoryStore,
        device_id: DeviceId,
        private: bool,
        peer_trust: TrustLevel,
    ) -> Self {
        Self {
            identity,
            store,
            device_id,
            private,
            peer_trust,
            last_report: None,
            last_error: None,
        }
    }

    /// The merge report from the most recent successful record,
    /// if any. A conflict or a rejection is in here — check it;
    /// a record that "succeeded" may still have been refused
    /// by the merge rules.
    pub fn last_report(&self) -> Option<&MergeReport> {
        self.last_report.as_ref()
    }

    /// The error from the most recent failed record, if any.
    /// A failed record leaves the store untouched.
    pub fn last_error(&self) -> Option<&SummariseError> {
        self.last_error.as_ref()
    }

    /// Compress a finished turn and record it as a signed Twin
    /// Memory entry. Returns the merge report, or `None` when
    /// the turn had no content and produced no entry.
    pub fn record(
        &mut self,
        task_id: &str,
        user_message: &str,
        answer: &str,
    ) -> Result<Option<MergeReport>, SummariseError> {
        let Some(summary) = summarise_turn(task_id, user_message, answer) else {
            return Ok(None);
        };
        match self.record_summary(&summary) {
            Ok(report) => {
                self.last_report = Some(report.clone());
                self.last_error = None;
                Ok(Some(report))
            }
            Err(e) => {
                self.last_report = None;
                self.last_error = Some(e);
                Err(self.last_error.take().expect("last_error was just set"))
            }
        }
    }

    /// Record an already-built summary. The summary goes through
    /// the Twin Memory merge path: it is signed into a one-entry
    /// delta store, verified, and merged into the main store, so
    /// every trust rule applies — bad signatures rejected,
    /// same-version conflicts reported, private entries dropped
    /// for untrusted peers.
    pub fn record_summary(&mut self, summary: &TurnSummary) -> Result<MergeReport, SummariseError> {
        let value = summary.to_value()?;
        let key = summary.key();
        let mut delta = TwinMemoryStore::new(self.identity);
        let entry = delta
            .set(self.identity, &key, &value, self.private, &self.device_id)
            .map_err(|e| match e {
                MemoryError::WrongTwin => SummariseError::WrongTwin,
                other => SummariseError::Memory(other),
            })?;
        // Defence in depth: verify the entry just signed before
        // it goes anywhere. If this ever fails, the store is not
        // merged and the error surfaces instead of a bad entry.
        entry
            .verify(&self.identity.verifying_key())
            .map_err(|_| SummariseError::BadSignature)?;
        Ok(self.store.merge(&delta, self.peer_trust))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::device::DeviceId;

    fn dev(name: &str) -> DeviceId {
        DeviceId(name.into())
    }

    fn summariser<'a>(
        twin: &'a TwinIdentity,
        store: &'a mut TwinMemoryStore,
    ) -> TurnSummariser<'a> {
        TurnSummariser::new(twin, store, dev("desktop"), false, TrustLevel::Paired)
    }

    #[test]
    fn summarise_turn_extracts_summary_and_facts() {
        let summary = summarise_turn(
            "turn-1",
            "My favourite colour is blue.",
            "Noted, blue it is. I will remember that.",
        )
        .unwrap();
        assert_eq!(summary.task_id, "turn-1");
        assert_eq!(summary.key(), "turn.summary.turn-1");
        assert!(summary.summary.contains("Noted"));
        assert!(!summary.summary.contains("remember"));
        assert!(
            summary.facts.iter().any(|f| f.contains("favourite colour")),
            "facts: {:?}",
            summary.facts
        );
    }

    #[test]
    fn empty_turn_produces_no_summary() {
        assert!(summarise_turn("turn-1", "", "").is_none());
        assert!(summarise_turn("turn-1", "   ", "\n\t").is_none());
    }

    #[test]
    fn summary_key_sanitises_task_id() {
        assert_eq!(summary_key("turn-1"), "turn.summary.turn-1");
        assert_eq!(summary_key("a/b|c d"), "turn.summary.a-b-c-d");
        assert_eq!(summary_key(""), "turn.summary.unknown");
    }

    #[test]
    fn record_produces_entry_verifying_against_twin_key() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut s = summariser(&twin, &mut store);
        let report = s
            .record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap()
            .unwrap();
        assert_eq!(report.applied, vec!["turn.summary.turn-1".to_string()]);
        assert!(report.conflicts.is_empty());
        assert!(report.rejected.is_empty());
        let entry = s.store.get("turn.summary.turn-1").unwrap();
        assert!(entry.verify(&twin.verifying_key()).is_ok());
        assert_eq!(entry.version, 1);
        assert!(entry.value.contains("Noted"));
        assert!(entry.value.contains("favourite colour"));
        assert!(s.last_report().is_some());
        assert!(s.last_error().is_none());
    }

    #[test]
    fn empty_turn_produces_no_entry() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut s = summariser(&twin, &mut store);
        assert!(s.record("turn-1", "", "").unwrap().is_none());
        assert!(s.store.is_empty());
        assert!(s.last_report().is_none());
    }

    #[test]
    fn conflicting_summary_is_reported_not_overwritten() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut s = summariser(&twin, &mut store);
        s.record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap();
        // Same task_id, different turn content: both summaries are
        // version 1, so the merge must report a conflict and keep
        // the first summary — never silently overwrite it.
        let report = s
            .record("turn-1", "My favourite colour is red.", "Noted, red.")
            .unwrap()
            .unwrap();
        assert_eq!(report.conflicts, vec!["turn.summary.turn-1".to_string()]);
        assert!(report.applied.is_empty());
        let entry = s.store.get("turn.summary.turn-1").unwrap();
        assert!(entry.value.contains("blue"));
        assert!(!entry.value.contains("red"));
    }

    #[test]
    fn summary_from_another_twin_is_rejected_not_applied() {
        let twin = TwinIdentity::generate();
        let other_twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        // A summariser for the other Twin, writing into this
        // Twin's store: the merge verifies against this store's
        // key, so the entry is rejected, not applied.
        let mut s = summariser(&other_twin, &mut store);
        let report = s
            .record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap()
            .unwrap();
        assert_eq!(report.rejected, vec!["turn.summary.turn-1".to_string()]);
        assert!(report.applied.is_empty());
        assert!(s.store.is_empty());
    }

    #[test]
    fn tampered_entry_fails_verification_and_replay_rejects_it() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut s = summariser(&twin, &mut store);
        s.record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap();
        let mut entry = s.store.get("turn.summary.turn-1").unwrap().clone();
        entry.value = "tampered".to_string();
        assert!(matches!(
            entry.verify(&twin.verifying_key()),
            Err(MemoryError::BadSignature)
        ));

        // The same tampering at the journal level: a committed
        // record whose value was changed after signing must fail
        // replay, not rebuild a store with a forged summary.
        let mut journal = s.store.journal().to_vec();
        journal[0].entry.value = "tampered".to_string();
        let twin_id = s.store.twin_id().clone();
        let key = twin.public_key_bytes();
        assert!(matches!(
            TwinMemoryStore::replay(&journal, &twin_id, key),
            Err(MemoryError::BadSignature)
        ));
    }

    #[test]
    fn private_summary_dropped_for_untrusted_peer_but_kept_for_paired() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut s = TurnSummariser::new(
            &twin,
            &mut store,
            dev("desktop"),
            true, // private
            TrustLevel::Untrusted,
        );
        let report = s
            .record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap()
            .unwrap();
        assert_eq!(
            report.dropped_private,
            vec!["turn.summary.turn-1".to_string()]
        );
        assert!(s.store.is_empty());

        // The same private summary, from a paired peer, is kept.
        let mut store = TwinMemoryStore::new(&twin);
        let mut s =
            TurnSummariser::new(&twin, &mut store, dev("desktop"), true, TrustLevel::Paired);
        let report = s
            .record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap()
            .unwrap();
        assert!(report.dropped_private.is_empty());
        assert_eq!(report.applied, vec!["turn.summary.turn-1".to_string()]);
        assert!(s.store.get("turn.summary.turn-1").unwrap().private);
    }

    #[test]
    fn summary_value_round_trips_as_json() {
        let summary = summarise_turn("turn-1", "My favourite colour is blue.", "Noted.").unwrap();
        let value = summary.to_value().unwrap();
        let back: TurnSummary = serde_json::from_str(&value).unwrap();
        assert_eq!(back, summary);
    }

    #[test]
    fn past_summaries_load_ranked_by_query() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut s = summariser(&twin, &mut store);
        s.record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap();
        s.record(
            "turn-2",
            "I like gardening on weekends.",
            "Gardening noted.",
        )
        .unwrap();
        drop(s);
        let past = load_past_summaries(&store, "favourite colour", 5);
        assert_eq!(past.len(), 2);
        assert_eq!(past[0].task_id, "turn-1");
        assert_eq!(past[1].task_id, "turn-2");
        assert_eq!(load_past_summaries(&store, "favourite colour", 1).len(), 1);
        assert!(load_past_summaries(&store, "anything", 0).is_empty());
    }

    #[test]
    fn past_context_block_lists_summaries_and_facts() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut s = summariser(&twin, &mut store);
        s.record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap();
        drop(s);
        let past = load_past_summaries(&store, "colour", 3);
        let block = past_context_block(&past);
        assert!(block.contains("Things I remember"));
        assert!(block.contains("Noted, blue"));
        assert!(block.contains("favourite colour"));
        assert!(past_context_block(&[]).is_empty());
    }

    #[test]
    fn damaged_summary_entries_are_skipped_not_fatal() {
        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut s = summariser(&twin, &mut store);
        s.record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap();
        drop(s);
        // A damaged entry under the same prefix: hand-written,
        // bad JSON. Recall must skip it, not fail.
        let mut delta = TwinMemoryStore::new(&twin);
        delta
            .set(
                &twin,
                "turn.summary.broken",
                "{not json",
                false,
                &DeviceId("desktop".into()),
            )
            .unwrap();
        store.merge(&delta, TrustLevel::Paired);
        let past = load_past_summaries(&store, "colour", 5);
        assert_eq!(past.len(), 1);
        assert_eq!(past[0].task_id, "turn-1");
    }
}
