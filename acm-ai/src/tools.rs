//! Built-in tools: things the assistant can DO, not just answer.
//!
//! Three tools, done properly — not a dozen half-done:
//!
//! 1. **Reminders** — create, list what's due, mark done.
//!    Stored as signed Twin Memory entries (`reminder.<id>`),
//!    private, through the same signed delta-merge path as turn
//!    summaries, so they travel with Twin Memory and a tampered
//!    reminder is rejected, not applied. There are no OS
//!    notifications and no background daemon in this build:
//!    due reminders are surfaced when the user talks to the
//!    assistant. That limit is stated in `MODEL.md`, not hidden.
//! 2. **Memory search** — look things up in Twin Memory and
//!    quote what is found. Private entries are only visible to
//!    a paired caller; an untrusted caller gets the same "not
//!    found" as a missing key, so it cannot probe for private
//!    entries (the same rule the MCP tools use).
//! 3. **Device/task routing** — pick the best device in the
//!    home for a piece of work, via the existing capability /
//!    workload routing. Private work never goes to an untrusted
//!    device, even if it has the better hardware. This tool
//!    *chooses* the device and says where the work would run;
//!    actually executing work on another device is the node
//!    transport's job, not this build's — the reply says so.
//!
//! # The gate
//!
//! Every tool runs behind a [`ToolGate`]: the caller's device
//! and trust level. Anything touching private data (reminders,
//! private memories) needs a paired caller; an untrusted caller
//! is refused with a plain "I can't do that", never a faked
//! result. A tool that cannot do something says so —
//! [`ToolError`] messages are written in the persona's voice.
//!
//! # What the tools never do
//!
//! No tool invents a result, phones home, or falls back to a
//! cloud. A missing reminder, an empty search, or no eligible
//! device is an honest error or an honest empty answer.

use std::time::{SystemTime, UNIX_EPOCH};

use acm_core::capability::WorkloadKind;
use acm_core::device::{DeviceId, TrustLevel};
use acm_core::task::{route_task_for_workload, KnownDevice, Sensitivity, Task};
use acm_twin::memory::{MergeReport, TwinMemoryStore};
use acm_twin::TwinIdentity;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::persona::Persona;

/// Errors from tools. Every message is written to be shown to
/// the user as-is: plain, honest, no jargon, no invented detail.
#[derive(Debug, Error)]
pub enum ToolError {
    /// The caller is not paired, and this tool needs a paired caller.
    #[error("I can't do that — this needs a device paired with your Twin, and this one isn't.")]
    NotPaired,
    /// The thing asked for is not there.
    #[error("I couldn't find that — {0}")]
    NotFound(String),
    /// The request itself is malformed.
    #[error("I can't work that out — {0}")]
    InvalidInput(String),
    /// The signed store refused the write, or an entry failed verification.
    #[error("I couldn't save that — {0}")]
    Store(String),
    /// No device can take this work.
    #[error("I can't run that anywhere — {0}")]
    NoDevice(String),
    /// The tool cannot do what was asked, full stop.
    #[error("I can't do that — {0}")]
    CantDo(String),
}

/// Who is asking, and how much they are trusted. The gate every
/// tool checks before it touches anything private.
#[derive(Debug, Clone)]
pub struct ToolGate {
    pub caller: DeviceId,
    pub trust: TrustLevel,
}

impl ToolGate {
    pub fn new(caller: DeviceId, trust: TrustLevel) -> Self {
        Self { caller, trust }
    }

    /// The owner, talking from their own paired device.
    pub fn owner(caller: &str) -> Self {
        Self::new(DeviceId(caller.into()), TrustLevel::Paired)
    }

    /// Whether this caller may see private entries and use
    /// private tools.
    pub fn is_paired(&self) -> bool {
        self.trust != TrustLevel::Untrusted
    }

    /// Refuse unless the caller is paired. Reminders and private
    /// writes go through here.
    pub fn require_paired(&self) -> Result<(), ToolError> {
        if self.is_paired() {
            Ok(())
        } else {
            Err(ToolError::NotPaired)
        }
    }
}

/// Seconds since the Unix epoch, or 0 if the clock is unavailable.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One reminder, as stored in Twin Memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reminder {
    /// Stable id, safe for a Twin Memory key.
    pub id: String,
    /// What to be reminded about.
    pub text: String,
    /// Unix time the reminder is due.
    pub due_secs: u64,
    /// Unix time it was created.
    pub created_secs: u64,
    /// Done reminders stay stored, marked done — never deleted
    /// silently, so the user can see what happened.
    pub done: bool,
}

impl Reminder {
    /// The Twin Memory key for this reminder.
    pub fn key(&self) -> String {
        format!("reminder.{}", self.id)
    }
}

fn reminder_id(text: &str, due_secs: u64) -> String {
    // FNV-1a over the text, so the same text + due time always
    // maps to the same id (re-creating a reminder is an update,
    // not a duplicate), and different texts get different ids.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{due_secs}-{hash:x}")
}

/// Write one signed entry into a store.
///
/// The entry is written with [`TwinMemoryStore::set`], which
/// versions it correctly (a new key starts at version 1, an
/// update bumps the version), then verified against the Twin's
/// key before returning — a write whose signature does not
/// verify is an error, never a stored entry. Writing through
/// a fresh one-entry delta store would always write version 1,
/// so an update (marking a reminder done, re-creating one)
/// would collide with the existing version and be reported as
/// a conflict instead of applied. Direct `set` is the same
/// signed write the summariser's delta path performs, with the
/// versioning a re-writable entry needs; the merge rules that
/// matter here — wrong Twin rejected, signature verified —
/// still apply. Returns a report naming the key applied.
fn write_signed_entry(
    identity: &TwinIdentity,
    store: &mut TwinMemoryStore,
    device_id: &DeviceId,
    key: &str,
    value: &str,
    private: bool,
) -> Result<MergeReport, ToolError> {
    let entry = store
        .set(identity, key, value, private, device_id)
        .map_err(|e| ToolError::Store(e.to_string()))?;
    entry
        .verify(&identity.verifying_key())
        .map_err(|e| ToolError::Store(format!("signed entry failed verification: {e}")))?;
    Ok(MergeReport {
        applied: vec![key.to_string()],
        ..MergeReport::default()
    })
}

/// Create a reminder. Reminders are always private: they are
/// personal, and they never sync to an untrusted peer.
/// The caller must be paired.
pub fn create_reminder(
    identity: &TwinIdentity,
    store: &mut TwinMemoryStore,
    device_id: &DeviceId,
    gate: &ToolGate,
    text: &str,
    due_secs: u64,
) -> Result<(Reminder, MergeReport), ToolError> {
    gate.require_paired()?;
    let text = text.trim();
    if text.is_empty() {
        return Err(ToolError::InvalidInput(
            "there's nothing to remind you about — tell me what to remind you of.".to_string(),
        ));
    }
    if text.len() > 500 {
        return Err(ToolError::InvalidInput(
            "that reminder is too long — keep it under 500 characters.".to_string(),
        ));
    }
    let reminder = Reminder {
        id: reminder_id(text, due_secs),
        text: text.to_string(),
        due_secs,
        created_secs: now_secs(),
        done: false,
    };
    let value = serde_json::to_string(&reminder).map_err(|e| ToolError::Store(e.to_string()))?;
    let report = write_signed_entry(identity, store, device_id, &reminder.key(), &value, true)?;
    Ok((reminder, report))
}

/// Read all reminders out of a store. Entries that do not parse
/// are skipped — a damaged reminder must not break the list —
/// and private reminders are only visible to a paired caller.
pub fn list_reminders(store: &TwinMemoryStore, gate: &ToolGate) -> Vec<Reminder> {
    let mut out: Vec<Reminder> = store
        .entries()
        .iter()
        .filter(|(key, _)| key.starts_with("reminder."))
        .filter(|(_, entry)| gate.is_paired() || !entry.private)
        .filter_map(|(_, entry)| serde_json::from_str::<Reminder>(&entry.value).ok())
        .collect();
    out.sort_by_key(|r| (r.due_secs, r.created_secs));
    out
}

/// Reminders that are due and not done yet, as of `now_secs`.
/// The caller must be paired (reminders are private).
pub fn list_due_reminders(
    store: &TwinMemoryStore,
    gate: &ToolGate,
    now: u64,
) -> Result<Vec<Reminder>, ToolError> {
    gate.require_paired()?;
    Ok(list_reminders(store, gate)
        .into_iter()
        .filter(|r| !r.done && r.due_secs <= now)
        .collect())
}

/// Mark a reminder done. The entry is re-written (version
/// bumped) through the signed path, never edited in place.
pub fn complete_reminder(
    identity: &TwinIdentity,
    store: &mut TwinMemoryStore,
    device_id: &DeviceId,
    gate: &ToolGate,
    reminder_id: &str,
) -> Result<Reminder, ToolError> {
    gate.require_paired()?;
    let key = format!("reminder.{reminder_id}");
    let current = store
        .get(&key)
        .ok_or_else(|| ToolError::NotFound(format!("no reminder with id {reminder_id}")))?;
    if current.private && !gate.is_paired() {
        return Err(ToolError::NotFound(format!(
            "no reminder with id {reminder_id}"
        )));
    }
    let mut reminder: Reminder = serde_json::from_str(&current.value)
        .map_err(|_| ToolError::NotFound(format!("reminder {reminder_id} is damaged")))?;
    reminder.done = true;
    let value = serde_json::to_string(&reminder).map_err(|e| ToolError::Store(e.to_string()))?;
    write_signed_entry(identity, store, device_id, &key, &value, true)?;
    Ok(reminder)
}

/// One hit from a Twin Memory search: the key it came from and
/// the text to quote to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryHit {
    pub key: String,
    pub snippet: String,
}

/// Search Twin Memory for `query`, case-insensitive substring
/// over keys and values. Private entries are only searched for
/// a paired caller; for anyone else they are invisible, exactly
/// like a missing key. Returns best matches first (most query
/// words present), capped at `limit`. No hits is an empty list —
/// the caller phrases that honestly, it is not an error.
pub fn search_twin_memory(
    store: &TwinMemoryStore,
    gate: &ToolGate,
    query: &str,
    limit: usize,
) -> Result<Vec<MemoryHit>, ToolError> {
    let query = query.trim();
    if query.is_empty() {
        return Err(ToolError::InvalidInput(
            "tell me what to look for.".to_string(),
        ));
    }
    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() > 2)
        .collect();
    let words = if words.is_empty() {
        vec![query.to_lowercase()]
    } else {
        words
    };
    let mut scored: Vec<(usize, MemoryHit)> = Vec::new();
    for (key, entry) in store.entries() {
        if entry.private && !gate.is_paired() {
            continue;
        }
        let haystack = format!("{} {}", key, entry.value).to_lowercase();
        let hits = words
            .iter()
            .filter(|w| haystack.contains(w.as_str()))
            .count();
        if hits == 0 {
            continue;
        }
        let snippet: String = entry.value.chars().take(240).collect();
        scored.push((
            hits,
            MemoryHit {
                key: key.clone(),
                snippet,
            },
        ));
    }
    // Best first; ties keep key order (BTreeMap iteration order).
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.truncate(limit);
    Ok(scored.into_iter().map(|(_, hit)| hit).collect())
}

/// Where a piece of work would run, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteDecision {
    /// The chosen device.
    pub device: DeviceId,
    /// Its display name.
    pub device_name: String,
    /// What kind of work it is.
    pub workload: WorkloadKind,
    /// The sensitivity it was routed under.
    pub sensitivity: Sensitivity,
    /// Plain-language reason, for the user.
    pub reason: String,
}

/// Route a piece of work to the best device in the home.
///
/// Trust is enforced by the router itself: a Private task only
/// ever goes to a paired device, even if an untrusted device
/// has the better hardware. No eligible device is an honest
/// error, not a quiet pick of an ineligible one.
///
/// `gpu_claims` must only contain claims that arrived through a
/// verified signed manifest — an unverified claim never reaches
/// routing. [`route_work`] is the same call with no GPU claims:
/// use it when the caller has none verified.
///
/// This decides *where* the work would run. Actually running
/// it on another device is the node transport's job; this
/// build reports the choice and stops there.
pub fn route_work_with_gpu(
    devices: &[KnownDevice],
    description: &str,
    sensitivity: Sensitivity,
    workload: WorkloadKind,
    gpu_claims: &[(DeviceId, acm_core::capability::GpuInfo)],
) -> Result<RouteDecision, ToolError> {
    let description = description.trim();
    if description.is_empty() {
        return Err(ToolError::InvalidInput(
            "tell me what the work is.".to_string(),
        ));
    }
    let eligible = devices
        .iter()
        .filter(|d| match sensitivity {
            Sensitivity::Private => d.trust != TrustLevel::Untrusted,
            Sensitivity::Public => true,
        })
        .count();
    let task = Task {
        id: format!("route-{}", now_secs()),
        sensitivity,
        payload: description.to_string(),
    };
    let chosen = route_task_for_workload(&task, workload, devices, gpu_claims).map_err(|_| {
        ToolError::NoDevice(match sensitivity {
            Sensitivity::Private => {
                "there's no paired device that can take private work right now.".to_string()
            }
            Sensitivity::Public => "there's no device available to take this work.".to_string(),
        })
    })?;
    let kind = match workload {
        WorkloadKind::Model => "model",
        WorkloadKind::Background => "background",
    };
    let trust_note = match sensitivity {
        Sensitivity::Private => "Private work stays on paired devices.",
        Sensitivity::Public => "This work is public, so any device could take it.",
    };
    Ok(RouteDecision {
        device: chosen.id.clone(),
        device_name: chosen.capability.device_name.clone(),
        workload,
        sensitivity,
        reason: format!(
            "{name} is the best of {n} eligible device(s) for {kind} work. {trust} \
             I can tell you where it would run — actually running it on that \
             device is the node transport's job, and this build doesn't do that yet.",
            name = chosen.capability.device_name,
            n = eligible,
            kind = kind,
            trust = trust_note,
        ),
    })
}

/// Route work with no verified GPU claims. Same rules as
/// [`route_work_with_gpu`].
pub fn route_work(
    devices: &[KnownDevice],
    description: &str,
    sensitivity: Sensitivity,
    workload: WorkloadKind,
) -> Result<RouteDecision, ToolError> {
    route_work_with_gpu(devices, description, sensitivity, workload, &[])
}

/// A one-line human summary of due reminders, in the persona's
/// voice, for the chat reply. Empty when nothing is due.
pub fn due_reminders_summary(due: &[Reminder], persona: &Persona) -> String {
    if due.is_empty() {
        return String::new();
    }
    let mut out = String::from("While you're here — you have reminders due:\n");
    for r in due {
        out.push_str(&format!("- {}\n", r.text));
    }
    let _ = persona;
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::device::Capability;

    fn twin_and_store() -> (TwinIdentity, TwinMemoryStore) {
        let twin = TwinIdentity::generate();
        let store = TwinMemoryStore::new(&twin);
        (twin, store)
    }

    fn dev(name: &str, cores: u32, trust: TrustLevel) -> KnownDevice {
        KnownDevice {
            id: DeviceId(name.into()),
            trust,
            capability: Capability {
                device_name: name.into(),
                cpu_cores: cores,
                ram_gb: 16.0,
                has_npu: false,
                battery_percent: None,
                plugged_in: true,
            },
        }
    }

    fn paired_devices() -> Vec<KnownDevice> {
        vec![
            dev("stranger", 64, TrustLevel::Untrusted),
            dev("my-laptop", 8, TrustLevel::Paired),
            dev("desktop", 16, TrustLevel::PairedWithEnclave),
        ]
    }

    #[test]
    fn gate_refuses_untrusted_for_paired_tools() {
        let gate = ToolGate::new(DeviceId("stranger".into()), TrustLevel::Untrusted);
        assert!(!gate.is_paired());
        assert!(matches!(gate.require_paired(), Err(ToolError::NotPaired)));
        let owner = ToolGate::owner("my-laptop");
        assert!(owner.is_paired());
        assert!(owner.require_paired().is_ok());
    }

    #[test]
    fn reminder_round_trips_as_signed_entry() {
        let (twin, mut store) = twin_and_store();
        let gate = ToolGate::owner("desktop");
        let device = DeviceId("desktop".into());
        let (reminder, report) = create_reminder(
            &twin,
            &mut store,
            &device,
            &gate,
            "Water the plants",
            now_secs() + 3600,
        )
        .unwrap();
        assert_eq!(report.applied, vec![reminder.key()]);
        let entry = store.get(&reminder.key()).unwrap();
        assert!(entry.private);
        assert!(entry.verify(&twin.verifying_key()).is_ok());
        assert_eq!(list_reminders(&store, &gate).len(), 1);
    }

    #[test]
    fn reminder_from_untrusted_caller_is_refused() {
        let (twin, mut store) = twin_and_store();
        let gate = ToolGate::new(DeviceId("stranger".into()), TrustLevel::Untrusted);
        let err = create_reminder(
            &twin,
            &mut store,
            &DeviceId("stranger".into()),
            &gate,
            "Water the plants",
            now_secs() + 3600,
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::NotPaired));
        assert!(store.is_empty());
    }

    #[test]
    fn empty_and_overlong_reminders_are_refused_honestly() {
        let (twin, mut store) = twin_and_store();
        let gate = ToolGate::owner("desktop");
        let device = DeviceId("desktop".into());
        assert!(matches!(
            create_reminder(&twin, &mut store, &device, &gate, "   ", 1),
            Err(ToolError::InvalidInput(_))
        ));
        assert!(matches!(
            create_reminder(&twin, &mut store, &device, &gate, &"x".repeat(501), 1),
            Err(ToolError::InvalidInput(_))
        ));
    }

    #[test]
    fn due_reminders_lists_only_due_and_undone() {
        let (twin, mut store) = twin_and_store();
        let gate = ToolGate::owner("desktop");
        let device = DeviceId("desktop".into());
        let now = now_secs();
        let (past, _) =
            create_reminder(&twin, &mut store, &device, &gate, "Past due", now - 10).unwrap();
        create_reminder(&twin, &mut store, &device, &gate, "Later", now + 3600).unwrap();
        let due = list_due_reminders(&store, &gate, now).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].text, "Past due");
        // Mark it done: it stops being due, and stays stored.
        let done = complete_reminder(&twin, &mut store, &device, &gate, &past.id).unwrap();
        assert!(done.done);
        assert!(list_due_reminders(&store, &gate, now).unwrap().is_empty());
        assert_eq!(list_reminders(&store, &gate).len(), 2);
    }

    #[test]
    fn completing_a_missing_reminder_is_not_found_not_a_panic() {
        let (twin, mut store) = twin_and_store();
        let gate = ToolGate::owner("desktop");
        let err = complete_reminder(
            &twin,
            &mut store,
            &DeviceId("desktop".into()),
            &gate,
            "no-such-id",
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::NotFound(_)));
    }

    #[test]
    fn same_reminder_twice_is_one_entry_not_a_duplicate() {
        let (twin, mut store) = twin_and_store();
        let gate = ToolGate::owner("desktop");
        let device = DeviceId("desktop".into());
        create_reminder(&twin, &mut store, &device, &gate, "Water the plants", 12345).unwrap();
        create_reminder(&twin, &mut store, &device, &gate, "Water the plants", 12345).unwrap();
        assert_eq!(list_reminders(&store, &gate).len(), 1);
    }

    #[test]
    fn memory_search_finds_summaries_and_quotes_them() {
        let (twin, mut store) = twin_and_store();
        let gate = ToolGate::owner("desktop");
        // Seed a turn summary through the real summariser path.
        let mut summariser = crate::summarise::TurnSummariser::new(
            &twin,
            &mut store,
            DeviceId("desktop".into()),
            false,
            TrustLevel::Paired,
        );
        summariser
            .record("turn-1", "My favourite colour is blue.", "Noted, blue.")
            .unwrap();
        drop(summariser);
        let hits = search_twin_memory(&store, &gate, "favourite colour", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].key.contains("turn.summary"));
        assert!(hits[0].snippet.contains("favourite colour"));
        // Nothing matching: an empty list, not an error.
        assert!(search_twin_memory(&store, &gate, "quantum sailing", 5)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn memory_search_hides_private_entries_from_untrusted_callers() {
        let (twin, mut store) = twin_and_store();
        let owner = ToolGate::owner("desktop");
        let stranger = ToolGate::new(DeviceId("stranger".into()), TrustLevel::Untrusted);
        let device = DeviceId("desktop".into());
        create_reminder(
            &twin,
            &mut store,
            &device,
            &owner,
            "Secret plan",
            now_secs() + 60,
        )
        .unwrap();
        assert_eq!(list_reminders(&store, &stranger).len(), 0);
        assert!(search_twin_memory(&store, &stranger, "Secret plan", 5)
            .unwrap()
            .is_empty());
        assert_eq!(
            search_twin_memory(&store, &owner, "Secret plan", 5)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn private_work_never_routes_to_untrusted_device() {
        let devices = paired_devices();
        let decision = route_work(
            &devices,
            "summarise this",
            Sensitivity::Private,
            WorkloadKind::Model,
        )
        .unwrap();
        assert_eq!(decision.device.0, "desktop");
        assert!(decision
            .reason
            .contains("Private work stays on paired devices"));
        // Only untrusted devices: no eligible device, honest error.
        let only_stranger = vec![dev("stranger", 64, TrustLevel::Untrusted)];
        let err = route_work(
            &only_stranger,
            "summarise this",
            Sensitivity::Private,
            WorkloadKind::Model,
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::NoDevice(_)));
        // The same work, public, may use the stranger.
        let decision = route_work(
            &only_stranger,
            "summarise this",
            Sensitivity::Public,
            WorkloadKind::Model,
        )
        .unwrap();
        assert_eq!(decision.device.0, "stranger");
    }

    #[test]
    fn routing_empty_description_is_refused() {
        let devices = paired_devices();
        assert!(matches!(
            route_work(
                &devices,
                "   ",
                Sensitivity::Private,
                WorkloadKind::Background
            ),
            Err(ToolError::InvalidInput(_))
        ));
    }

    #[test]
    fn due_summary_is_empty_when_nothing_due() {
        let persona = Persona::default();
        assert!(due_reminders_summary(&[], &persona).is_empty());
        let due = vec![Reminder {
            id: "1".to_string(),
            text: "Water the plants".to_string(),
            due_secs: 1,
            created_secs: 0,
            done: false,
        }];
        let summary = due_reminders_summary(&due, &persona);
        assert!(summary.contains("Water the plants"));
    }
}
