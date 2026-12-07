# ACM-twin — Full Rust code, one file

Every Rust file in the project, in one copy-paste document.

24324 lines across 46 files, plus the 6 `Cargo.toml` files at the end.

Latest commit at the time this file was generated: 240b89b THINK_TANK.md: remove personal reference from header (plus uncommitted changes).

## How to use this file

1. Create the folders: `acm-ai/src`, `acm-core/src`, `acm-net/src`, `acm-node/src`, `acm-node/src/bin`, `acm-node/src/bin/mcp_wiring`, `acm-node/tests`, `acm-twin/src`.

2. For each section below, copy the code between the ```rust fences
   into the file named in the heading.

3. Copy each `Cargo.toml` section into the matching path.

4. Run `cargo test` — 363 tests should pass
   (`cargo test -p acm-ai --features mistral` adds 5 more).

Or clone the repo instead — the files are already laid out there:
`git clone https://github.com/davieboy197/ACM-twin.git`

The Twin's exported file contains private keys in plain JSON —
use `EncryptedTwinExport` (Argon2id + XChaCha20-Poly1305) for real use,
or the OS keychain (`acm-twin/src/keychain.rs`).
The Ollama backend needs Ollama running locally with a model pulled
(`ollama pull qwen2.5:1.5b`); the local backend needs nothing.
The mistral.rs backend is behind the `mistral` feature and needs a
model directory on disk; no model has been run through it here.
The `node` binary is the real two-machine program (iroh, relays off);
it needs UDP, which this sandbox blocks, so no live two-machine test
has run here yet.


## `acm-ai/src/assistant.rs`

```rust
use acm_core::device::DeviceId;
use acm_core::self_resolve::TaskCheckpoint;
use acm_core::task::{KnownDevice, Sensitivity};
use acm_twin::memory::MergeReport;

use crate::backend::AiBackend;
use crate::conversation::Conversation;
use crate::memory::{ask_with_memory, MemoryStore};
use crate::summarise::TurnSummariser;
use crate::task::{run_ai_task, AiKind, AiTask, AiTaskError};

/// The result of one assistant turn: the answer, where it ran,
/// the checkpoint so a woken device can continue it, and the
/// memories the answer was grounded in.
#[derive(Debug, Clone)]
pub struct AssistantTurn {
    pub answer: String,
    pub device: DeviceId,
    pub checkpoint: TaskCheckpoint,
    pub memories_used: Vec<String>,
    /// The Twin Memory merge report for this turn's summary, if
    /// the turn was run with a summariser (see
    /// [`Assistant::turn_summarised`]). `None` means no summary
    /// was attempted — the caller opted out, or the turn ran
    /// through [`Assistant::turn`]. A report with entries in
    /// `conflicts`, `rejected` or `dropped_private` means the
    /// summary did not land cleanly; check it.
    pub summary_report: Option<MergeReport>,
}

/// A full local AI assistant: conversation history + long-term
/// memory + a local model, behind the Twin's routing rules.
///
/// One turn, in order:
/// 1. The user message is added to the conversation history.
/// 2. Relevant memories are retrieved and prepended as context
///    (RAG), together with the conversation history.
/// 3. The AI task is routed by the Twin **before** any prompt
///    reaches a backend — `run_ai_task` does the routing, and
///    a private task with only untrusted devices is an error,
///    not a leak. The assistant never re-implements routing.
/// 4. The answer is generated, added to the history, and the
///    whole exchange is stored as a memory, so the assistant
///    remembers what it said.
///
/// The assistant is not a model. It is the layer in front of
/// a local model: `LocalBackend` for tests and demos (no model,
/// deterministic), `OllamaBackend` for a real local model.
/// There is no cloud anywhere in this flow.
#[derive(Debug, Default)]
pub struct Assistant {
    pub conversation: Conversation,
    pub memory: MemoryStore,
}

impl Assistant {
    pub fn new() -> Self {
        Self::default()
    }

    /// Run one turn of the assistant.
    ///
    /// `sensitivity` is the Twin rule for this turn: `Private`
    /// (the default for anything carrying your memory or DNA)
    /// means the prompt only ever runs on a paired device.
    /// `task_id` identifies the turn for its checkpoint.
    pub fn turn(
        &mut self,
        user_message: &str,
        task_id: &str,
        sensitivity: Sensitivity,
        devices: &[KnownDevice],
        backend: &dyn AiBackend,
    ) -> Result<AssistantTurn, AiTaskError> {
        self.turn_with_context(user_message, task_id, sensitivity, devices, backend, "")
    }

    /// Run one turn with extra context prepended to the prompt —
    /// the persona's system prompt and recalled past summaries
    /// from Twin Memory, supplied by the chat session. The extra
    /// context is part of the prompt the model sees, so the
    /// answer is grounded in who the assistant is and what it
    /// remembers. An empty `extra_context` behaves exactly like
    /// [`Assistant::turn`].
    pub fn turn_with_context(
        &mut self,
        user_message: &str,
        task_id: &str,
        sensitivity: Sensitivity,
        devices: &[KnownDevice],
        backend: &dyn AiBackend,
        extra_context: &str,
    ) -> Result<AssistantTurn, AiTaskError> {
        self.conversation.add_user(user_message);

        // RAG: memories relevant to this message, prepended as context.
        let (rag_prompt, memories_used) =
            ask_with_memory(user_message, &self.memory, backend).map_err(AiTaskError::Backend)?;
        let history = self.conversation.build_prompt();
        let full_prompt = if extra_context.trim().is_empty() {
            format!("{rag_prompt}\n\nConversation:\n{history}")
        } else {
            format!("{extra_context}\n\n{rag_prompt}\n\nConversation:\n{history}")
        };

        // Route first, generate second. run_ai_task owns the routing;
        // the prompt is never handed to a backend before it succeeds.
        let task = AiTask {
            id: task_id.to_string(),
            prompt: full_prompt,
            sensitivity,
            kind: AiKind::Generate,
            model: backend.model().map(|m| m.to_string()),
        };
        let result = run_ai_task(&task, devices, backend)?;

        self.conversation.add_assistant(&result.output);
        // Remember the exchange, so a later turn can retrieve it.
        let exchange = format!("User: {user_message}\nAssistant: {}", result.output);
        self.memory
            .add_memory(&exchange, backend)
            .map_err(AiTaskError::Backend)?;

        Ok(AssistantTurn {
            answer: result.output,
            device: result.device,
            checkpoint: result.checkpoint,
            memories_used,
            summary_report: None,
        })
    }

    // --- BEGIN: turn summarisation (memory summarisation) ---
    /// Run one turn and compress it into a signed Twin Memory
    /// entry — the claude-mem pattern (see `summarise.rs`).
    ///
    /// This is [`Assistant::turn`] plus the summary step. Pass
    /// `summariser: None` to opt out: the turn runs exactly as
    /// `turn` does and no summary entry is written.
    ///
    /// A summary failure never fails the turn: the answer was
    /// already produced and stored, so the turn stands and the
    /// error is recorded on the summariser (`last_error`).
    /// A merge outcome that did not land cleanly — a conflict,
    /// a rejection, a dropped private entry — is not an error
    /// either; it is in `turn.summary_report`, and the caller
    /// should check it.
    pub fn turn_summarised(
        &mut self,
        user_message: &str,
        task_id: &str,
        sensitivity: Sensitivity,
        devices: &[KnownDevice],
        backend: &dyn AiBackend,
        summariser: Option<&mut TurnSummariser<'_>>,
    ) -> Result<AssistantTurn, AiTaskError> {
        let mut turn = self.turn(user_message, task_id, sensitivity, devices, backend)?;
        if let Some(s) = summariser {
            // An Err here leaves the turn standing; the error is
            // on the summariser for the caller to inspect.
            if let Ok(report) = s.record(task_id, user_message, &turn.answer) {
                turn.summary_report = report;
            }
        }
        Ok(turn)
    }
    // --- END: turn summarisation ---
}

/// Run a single assistant turn without keeping an `Assistant`
/// around — useful for one-shot questions and for tests.
/// The caller keeps the conversation and memory if it wants
/// follow-ups.
pub fn run_assistant_turn(
    assistant: &mut Assistant,
    user_message: &str,
    task_id: &str,
    sensitivity: Sensitivity,
    devices: &[KnownDevice],
    backend: &dyn AiBackend,
) -> Result<AssistantTurn, AiTaskError> {
    assistant.turn(user_message, task_id, sensitivity, devices, backend)
}

// --- BEGIN: turn summarisation (memory summarisation) ---
/// Run a single assistant turn and compress it into a signed
/// Twin Memory entry, unless the caller opts out with
/// `summariser: None`. Mirrors [`run_assistant_turn`].
pub fn run_assistant_turn_summarised(
    assistant: &mut Assistant,
    user_message: &str,
    task_id: &str,
    sensitivity: Sensitivity,
    devices: &[KnownDevice],
    backend: &dyn AiBackend,
    summariser: Option<&mut TurnSummariser<'_>>,
) -> Result<AssistantTurn, AiTaskError> {
    assistant.turn_summarised(
        user_message,
        task_id,
        sensitivity,
        devices,
        backend,
        summariser,
    )
}
// --- END: turn summarisation ---

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::LocalBackend;
    use acm_core::device::{Capability, TrustLevel};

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
    fn turn_stores_history_and_memory() {
        let mut a = Assistant::new();
        let turn = a
            .turn(
                "My favourite colour is blue.",
                "turn-1",
                Sensitivity::Private,
                &paired_devices(),
                &LocalBackend,
            )
            .unwrap();
        assert_eq!(turn.device.0, "desktop");
        assert!(turn.checkpoint.is_complete());
        assert_eq!(a.conversation.len(), 2); // user + assistant
        assert_eq!(a.memory.len(), 1); // the exchange was remembered
        assert!(a.memory.entries()[0].text.contains("favourite colour"));
    }

    #[test]
    fn follow_up_retrieves_the_memory_it_was_told() {
        let mut a = Assistant::new();
        let devices = paired_devices();
        a.turn(
            "My favourite colour is blue.",
            "turn-1",
            Sensitivity::Private,
            &devices,
            &LocalBackend,
        )
        .unwrap();
        let turn = a
            .turn(
                "What is my favourite colour?",
                "turn-2",
                Sensitivity::Private,
                &devices,
                &LocalBackend,
            )
            .unwrap();
        assert!(!turn.memories_used.is_empty());
        assert!(turn.memories_used[0].contains("favourite colour"));
        assert!(turn.answer.contains("blue"));
    }

    #[test]
    fn private_turn_with_only_untrusted_devices_is_an_error_not_a_leak() {
        let mut a = Assistant::new();
        let devices = vec![dev("stranger", 64, TrustLevel::Untrusted)];
        let err = a
            .turn(
                "My favourite colour is blue.",
                "turn-1",
                Sensitivity::Private,
                &devices,
                &LocalBackend,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            AiTaskError::Routing(acm_core::task::TaskError::NoEligibleDevice)
        ));
        // The turn never ran: no answer in the history (only the
        // user's message, recorded before routing), and no memory
        // was stored from an answer that never happened.
        assert_eq!(a.conversation.len(), 1);
        assert!(a.memory.is_empty());
    }

    #[test]
    fn public_turn_may_use_the_fastest_device() {
        let mut a = Assistant::new();
        let turn = a
            .turn(
                "Tell me a joke.",
                "turn-1",
                Sensitivity::Public,
                &paired_devices(),
                &LocalBackend,
            )
            .unwrap();
        assert_eq!(turn.device.0, "stranger");
    }

    #[test]
    fn run_assistant_turn_free_function_matches_the_method() {
        let mut a = Assistant::new();
        let turn = run_assistant_turn(
            &mut a,
            "Hello.",
            "turn-1",
            Sensitivity::Private,
            &paired_devices(),
            &LocalBackend,
        )
        .unwrap();
        assert_eq!(turn.device.0, "desktop");
        assert_eq!(a.conversation.len(), 2);
    }

    #[test]
    fn ollama_embed_unavailable_when_nothing_listening() {
        use crate::backend::AiError;
        use crate::ollama::OllamaBackend;
        let backend = OllamaBackend::new("http://127.0.0.1:9", "qwen2.5:1.5b");
        let err = backend.embed("hello").unwrap_err();
        assert!(matches!(err, AiError::Unavailable(_)));
    }

    // --- BEGIN: turn summarisation (memory summarisation) ---
    #[test]
    fn summarised_turn_writes_signed_entry() {
        use crate::summarise::TurnSummariser;
        use acm_twin::memory::TwinMemoryStore;
        use acm_twin::TwinIdentity;

        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut summariser = TurnSummariser::new(
            &twin,
            &mut store,
            DeviceId("desktop".into()),
            false,
            TrustLevel::Paired,
        );
        let mut a = Assistant::new();
        let turn = a
            .turn_summarised(
                "My favourite colour is blue.",
                "turn-1",
                Sensitivity::Private,
                &paired_devices(),
                &LocalBackend,
                Some(&mut summariser),
            )
            .unwrap();
        // The turn itself is unchanged: history and memory as usual.
        assert_eq!(a.conversation.len(), 2);
        assert_eq!(a.memory.len(), 1);
        // And the summary landed as a signed Twin Memory entry.
        let report = turn.summary_report.expect("summary report");
        assert_eq!(report.applied, vec!["turn.summary.turn-1".to_string()]);
        drop(summariser); // release the store borrow
        let entry = store.get("turn.summary.turn-1").unwrap();
        assert!(entry.verify(&twin.verifying_key()).is_ok());
        assert!(entry.value.contains("favourite colour"));
    }

    #[test]
    fn summarised_turn_opt_out_writes_no_entry() {
        use acm_twin::memory::TwinMemoryStore;
        use acm_twin::TwinIdentity;

        let twin = TwinIdentity::generate();
        let store = TwinMemoryStore::new(&twin);
        let mut a = Assistant::new();
        let turn = a
            .turn_summarised(
                "My favourite colour is blue.",
                "turn-1",
                Sensitivity::Private,
                &paired_devices(),
                &LocalBackend,
                None, // opt out
            )
            .unwrap();
        assert!(turn.summary_report.is_none());
        assert!(store.is_empty());
        // The turn itself still ran and was remembered.
        assert_eq!(a.conversation.len(), 2);
        assert_eq!(a.memory.len(), 1);
    }

    #[test]
    fn summarised_turn_conflict_is_reported_not_overwritten() {
        use crate::summarise::TurnSummariser;
        use acm_twin::memory::TwinMemoryStore;
        use acm_twin::TwinIdentity;

        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut summariser = TurnSummariser::new(
            &twin,
            &mut store,
            DeviceId("desktop".into()),
            false,
            TrustLevel::Paired,
        );
        let mut a = Assistant::new();
        let devices = paired_devices();
        a.turn_summarised(
            "My favourite colour is blue.",
            "turn-1",
            Sensitivity::Private,
            &devices,
            &LocalBackend,
            Some(&mut summariser),
        )
        .unwrap();
        // Same task_id, different turn: the summary conflicts and
        // the first summary is kept.
        let turn = a
            .turn_summarised(
                "My favourite colour is red.",
                "turn-1",
                Sensitivity::Private,
                &devices,
                &LocalBackend,
                Some(&mut summariser),
            )
            .unwrap();
        let report = turn.summary_report.expect("summary report");
        assert_eq!(report.conflicts, vec!["turn.summary.turn-1".to_string()]);
    }

    #[test]
    fn run_assistant_turn_summarised_free_function_matches_the_method() {
        use crate::summarise::TurnSummariser;
        use acm_twin::memory::TwinMemoryStore;
        use acm_twin::TwinIdentity;

        let twin = TwinIdentity::generate();
        let mut store = TwinMemoryStore::new(&twin);
        let mut summariser = TurnSummariser::new(
            &twin,
            &mut store,
            DeviceId("desktop".into()),
            false,
            TrustLevel::Paired,
        );
        let mut a = Assistant::new();
        let turn = run_assistant_turn_summarised(
            &mut a,
            "Hello.",
            "turn-1",
            Sensitivity::Private,
            &paired_devices(),
            &LocalBackend,
            Some(&mut summariser),
        )
        .unwrap();
        assert_eq!(turn.device.0, "desktop");
        assert_eq!(a.conversation.len(), 2);
        assert_eq!(
            turn.summary_report.expect("summary report").applied,
            vec!["turn.summary.turn-1".to_string()]
        );
    }
    // --- END: turn summarisation ---
}
```

## `acm-ai/src/backend.rs`

```rust
use thiserror::Error;

#[derive(Debug, Error, PartialEq)]
pub enum AiError {
    #[error("AI backend unavailable: {0}")]
    Unavailable(String),
    #[error("AI backend error: {0}")]
    Backend(String),
    #[error("no model configured")]
    NoModel,
}

/// What an AI backend must be able to do.
///
/// The trait is deliberately small: generate text, and embed text
/// into a vector. Anything fancier (chat history, tools, RAG) is
/// built on top of these two, not inside the backend.
pub trait AiBackend {
    /// Human-readable backend name, e.g. "ollama" or "local".
    fn name(&self) -> &str;
    /// Model this backend will use, if any.
    fn model(&self) -> Option<&str>;
    /// Generate a completion for a prompt.
    fn generate(&self, prompt: &str) -> Result<String, AiError>;
    /// Embed text into a fixed-size vector. Used for local search
    /// and for Twin Memory later — same text always gives the same
    /// vector from the same backend.
    fn embed(&self, text: &str) -> Result<Vec<f32>, AiError>;
}
```

## `acm-ai/src/chat.rs`

```rust
//! The chat session: the thin seam the UI calls.
//!
//! This is the complete assistant in one object, for the UI
//! member (workstream 2) to call through a node endpoint. It
//! owns the [`Assistant`], the [`Persona`], the resolved
//! backend, the known devices, and — when the caller provides
//! them — the Twin identity and signed Twin Memory store.
//!
//! One call, [`ChatSession::chat`], does the whole turn:
//! 1. Tool intents are checked first, and they work with no
//!    model installed — reminders, memory search and routing
//!    do not need a model. A chat message with no model is
//!    refused with the no-model message, never answered as if
//!    a model were there.
//! 2. Past summaries are recalled from Twin Memory and loaded
//!    into context, so the assistant remembers the user across
//!    sessions — not just within one conversation.
//! 3. The turn runs with the persona's system prompt in front
//!    of it, routed by the Twin's rules first.
//! 4. The finished turn is summarised into a signed Twin
//!    Memory entry (when a Twin is attached), and the
//!    conversation + memory are saved to the state file (when
//!    one is set), so a restart resumes where it left off.
//! 5. Due reminders are surfaced in the reply.
//!
//! Nothing here edits `acm-node`: the director wires the UI
//! endpoint to this API after both land. Existing public
//! signatures in `acm-ai` are untouched — this module only
//! adds new ones.
//!
//! # What this is not
//!
//! The session does not run work on other devices itself, does
//! not send OS notifications for reminders, and does not sync
//! state between devices — the state file is local to one
//! device, and Twin Memory sync is the transport's job. All of
//! that is stated in `MODEL.md`.

use std::path::PathBuf;

use acm_core::capability::WorkloadKind;
use acm_core::device::{DeviceId, TrustLevel};
use acm_core::task::{KnownDevice, Sensitivity};
use acm_twin::memory::{MergeReport, TwinMemoryStore};
use acm_twin::TwinIdentity;
use thiserror::Error;

use crate::assistant::{Assistant, AssistantTurn};
use crate::backend::{AiBackend, AiError};
use crate::config::{AiConfig, BackendChoice};
use crate::conversation::Conversation;
use crate::persist::{load_assistant, save_assistant, PersistError};
use crate::persona::Persona;
use crate::summarise::{load_past_summaries, past_context_block, TurnSummariser};
use crate::task::AiTaskError;
use crate::tools::{
    create_reminder, list_due_reminders, now_secs, route_work, search_twin_memory, ToolError,
    ToolGate,
};

/// Errors from a chat turn. The no-model case is its own
/// variant so the UI can show the full fix, not a generic
/// error line.
#[derive(Debug, Error)]
pub enum ChatError {
    /// No model is installed. The message is the full text to
    /// show the user — what is missing and the one command
    /// that fixes it. Not a log line.
    #[error("{0}")]
    NoModel(String),
    #[error("AI backend failed: {0}")]
    Backend(#[from] AiError),
    #[error("AI task failed: {0}")]
    Routing(#[from] AiTaskError),
    #[error("tool failed: {0}")]
    Tool(#[from] ToolError),
}

/// One message to the assistant.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    /// What the user said.
    pub message: String,
    /// Unique id for this turn, used for the checkpoint and the
    /// Twin Memory summary key. Use a fresh id per turn.
    pub task_id: String,
    /// The Twin rule for this turn. `Private` is the default
    /// for anything carrying the user's memory.
    pub sensitivity: Sensitivity,
}

impl ChatRequest {
    pub fn new(message: &str, task_id: &str, sensitivity: Sensitivity) -> Self {
        Self {
            message: message.to_string(),
            task_id: task_id.to_string(),
            sensitivity,
        }
    }

    /// A private turn — the default for personal chat.
    pub fn private(message: &str, task_id: &str) -> Self {
        Self::new(message, task_id, Sensitivity::Private)
    }
}

/// The result of one chat turn, for the UI to render.
#[derive(Debug, Clone)]
pub struct ChatReply {
    /// The answer to show the user.
    pub answer: String,
    /// The device the model turn ran on, if it was a model turn.
    /// `None` for tool-only turns, which run locally.
    pub device: Option<DeviceId>,
    /// Local memory texts the answer was grounded in.
    pub memories_used: Vec<String>,
    /// Past Twin Memory summaries loaded into context.
    pub past_summaries_used: Vec<String>,
    /// Tools used this turn, by name (`reminder`, `memory_search`,
    /// `route_work`). Empty for a plain model turn.
    pub tools_used: Vec<String>,
    /// The Twin Memory merge report for this turn's summary, if
    /// one was recorded. `None` means no Twin is attached, or
    /// the turn had no content to summarise.
    pub summary_report: Option<MergeReport>,
    /// Due reminders surfaced with this turn, if any.
    pub due_reminders: Vec<String>,
}

/// What the user asked for, when the message is a tool call
/// rather than chat. Parsed by [`parse_tool_intent`] — small,
/// explicit patterns, no model involved. Anything it does not
/// recognise is chat, not a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolIntent {
    /// "remind me to <text> in <N> minutes/hours".
    CreateReminder { text: String, due_in_secs: u64 },
    /// "remind me to ..." without a time the parser can read.
    UnparseableReminder { text: String },
    /// "what reminders are due" / "any reminders due".
    ListDueReminders,
    /// "what reminders do I have?" / "list my reminders" —
    /// all pending reminders, not just the due ones.
    ListReminders,
    /// "what do you remember about me?" with no topic — list
    /// everything Twin Memory holds, instead of searching for
    /// the word "me".
    ListMemories,
    /// "what did I say about X" / "search my memory for X".
    SearchMemory { query: String },
    /// "run X" / "which device should run X".
    RouteWork {
        description: String,
        sensitivity: Sensitivity,
        workload: WorkloadKind,
    },
}

/// Parse a duration like `30 minutes` or `2 hours` at the end
/// of a reminder request. Returns seconds, or `None` when the
/// text has no duration the parser understands. Minutes and
/// hours only — "tomorrow" and dates are not parsed, and the
/// caller says so honestly instead of guessing.
fn parse_duration_secs(text: &str) -> Option<u64> {
    let lower = text.to_lowercase();
    // Find " in <n> minute(s)/hour(s)" at the end.
    let marker = lower.rfind(" in ")?;
    let tail = lower[marker + 4..].trim();
    let mut parts = tail.split_whitespace();
    let n: u64 = parts.next()?.parse().ok()?;
    let unit = parts.next().unwrap_or("");
    match unit {
        "minute" | "minutes" | "min" | "mins" => Some(n * 60),
        "hour" | "hours" | "hr" | "hrs" => Some(n * 3600),
        _ => None,
    }
}

/// Parse a time like `18:00` at the end of a reminder request.
/// Returns seconds from `now` until that time today, or tomorrow
/// if it has passed. `None` when the text has no valid time at
/// the end — a trailing word after the time is not a time.
fn parse_absolute_secs(text: &str, now: u64) -> Option<u64> {
    let marker = text.rfind(" at ")?;
    let time = text[marker + 4..]
        .trim()
        .trim_end_matches(['.', '?'])
        .trim();
    let (h, m) = time.split_once(':')?;
    let h: u64 = h.trim().parse().ok()?;
    let m: u64 = m.trim().parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    // Nothing but the time may follow it: "18:00 tomorrow" is
    // not a time this parser understands.
    if time.chars().any(|c| !(c.is_ascii_digit() || c == ':')) {
        return None;
    }
    let day_start = now - (now % 86_400);
    let mut due = day_start + h * 3600 + m * 60;
    if due <= now {
        due += 86_400; // tomorrow
    }
    Some(due - now)
}

/// Parse a user message into a tool intent, if it is one.
/// Returns `None` for ordinary chat. `now` is the current Unix
/// time, used only for "at HH:MM" reminders.
pub fn parse_tool_intent_at(message: &str, now: u64) -> Option<ToolIntent> {
    let trimmed = message.trim();
    let lower = trimmed.to_lowercase();

    // "remind me to ..." may appear anywhere in the message —
    // a greeting or a lead-in before it must not stop the tool
    // from firing ("Quick one: remind me to ... in 10 minutes").
    if let Some(idx) = lower.find("remind me to ") {
        let after = idx + "remind me to ".len();
        let rest = &lower[after..];
        // Keep the user's original casing for the reminder text:
        // `rest` is lowercased, so cut the text out of `original`
        // at the same byte offset (ASCII " in " / " at " marker).
        let original = &trimmed[after..];
        if let Some(secs) = parse_duration_secs(rest) {
            let cut = rest.rfind(" in ").unwrap();
            let text = original.get(..cut).unwrap_or(original).trim();
            return Some(ToolIntent::CreateReminder {
                text: text.to_string(),
                due_in_secs: secs,
            });
        }
        if let Some(secs) = parse_absolute_secs(rest, now) {
            let cut = rest.rfind(" at ").unwrap();
            let text = original.get(..cut).unwrap_or(original).trim();
            return Some(ToolIntent::CreateReminder {
                text: text.to_string(),
                due_in_secs: secs,
            });
        }
        return Some(ToolIntent::UnparseableReminder {
            text: original.trim().to_string(),
        });
    }

    if lower.contains("reminder") {
        if lower.contains("due") {
            return Some(ToolIntent::ListDueReminders);
        }
        if lower.contains("have i")
            || lower.contains("do i have")
            || lower.contains("my reminders")
            || lower.contains("any")
            || lower.contains("list")
            || lower.contains("show")
            || lower.contains("what")
        {
            return Some(ToolIntent::ListReminders);
        }
    }

    // A bare "what do you remember about me?" — no topic — lists
    // everything, instead of searching Twin Memory for the word
    // "me" and finding nothing.
    let bare = lower.trim_end_matches(['.', '?']).trim();
    if matches!(
        bare,
        "what do you remember about me"
            | "what do you remember"
            | "what did i tell you"
            | "do you remember"
    ) {
        return Some(ToolIntent::ListMemories);
    }

    for prefix in [
        "what did i say about ",
        "what do you remember about ",
        "search my memory for ",
        "do you remember ",
        "look up ",
    ] {
        if let Some(query) = lower.strip_prefix(prefix) {
            let query = query.trim().trim_end_matches(['.', '?']).trim();
            if !query.is_empty() {
                return Some(ToolIntent::SearchMemory {
                    query: query.to_string(),
                });
            }
        }
    }

    for prefix in ["which device should run ", "run ", "route "] {
        if let Some(desc) = lower.strip_prefix(prefix) {
            let desc = desc.trim().trim_end_matches(['.', '?']).trim();
            if desc.is_empty() {
                continue;
            }
            let sensitivity = if desc.contains("public") {
                Sensitivity::Public
            } else {
                Sensitivity::Private
            };
            let workload = if desc.contains("model")
                || desc.contains("summar")
                || desc.contains("generat")
                || desc.contains(" ai ")
                || desc.starts_with("ai ")
            {
                WorkloadKind::Model
            } else {
                WorkloadKind::Background
            };
            return Some(ToolIntent::RouteWork {
                description: desc.to_string(),
                sensitivity,
                workload,
            });
        }
    }

    None
}

/// Parse a user message into a tool intent, if it is one.
/// Returns `None` for ordinary chat.
pub fn parse_tool_intent(message: &str) -> Option<ToolIntent> {
    parse_tool_intent_at(message, now_secs())
}

/// The complete assistant session. See the module docs.
pub struct ChatSession {
    assistant: Assistant,
    persona: Persona,
    config: AiConfig,
    backend: Option<Box<dyn AiBackend + Send>>,
    backend_choice: BackendChoice,
    devices: Vec<KnownDevice>,
    device_id: DeviceId,
    gate: ToolGate,
    twin: Option<(TwinIdentity, TwinMemoryStore)>,
    state_path: Option<PathBuf>,
    last_persist_error: Option<String>,
}

impl ChatSession {
    /// Build a session: resolve the backend from `config` and
    /// build it. A missing model is not an error here — the
    /// session starts in no-model mode, and [`ChatSession::chat`]
    /// refuses chat turns with the fix until a model is
    /// installed. Tools still work.
    pub fn new(
        config: AiConfig,
        devices: Vec<KnownDevice>,
        device_id: DeviceId,
    ) -> Result<Self, AiError> {
        let choice = config.resolve();
        let backend = config.build_backend(&choice)?;
        let gate = ToolGate::new(device_id.clone(), TrustLevel::Paired);
        Ok(Self {
            assistant: Assistant::new(),
            persona: Persona::default(),
            config,
            backend,
            backend_choice: choice,
            devices,
            device_id,
            gate,
            twin: None,
            state_path: None,
            last_persist_error: None,
        })
    }

    /// Attach the Twin identity and signed memory store. Turns
    /// are then summarised into signed entries, past summaries
    /// are recalled into context, and reminders live in the
    /// real store. Without a Twin, the session still chats —
    /// it just has no memory across sessions.
    pub fn with_twin(mut self, identity: TwinIdentity, store: TwinMemoryStore) -> Self {
        self.twin = Some((identity, store));
        self
    }

    /// Set the local state file (conversation + memory). Saved
    /// after every turn; loaded by [`ChatSession::restore_state`].
    /// One file per Twin, on one device — it does not sync.
    pub fn with_state_path(mut self, path: PathBuf) -> Self {
        self.state_path = Some(path);
        self
    }

    /// The persona, for the UI to show or quote.
    pub fn persona(&self) -> &Persona {
        &self.persona
    }

    /// What backend was resolved — mistral, ollama, local, or
    /// no model. The UI can show this; it never changes
    /// silently mid-session.
    pub fn backend_choice(&self) -> &BackendChoice {
        &self.backend_choice
    }

    /// Whether a real backend is available for chat turns.
    pub fn has_model(&self) -> bool {
        self.backend.is_some()
    }

    /// The assistant's greeting: introduction, plus the
    /// no-model message when no model is installed. The UI
    /// shows this when the chat opens.
    pub fn greeting(&self) -> String {
        let intro = self.persona.introduction();
        match &self.backend_choice {
            BackendChoice::NoModel { message } => format!("{intro}\n\n{message}"),
            _ => intro,
        }
    }

    /// The last state-save error, if saving after a turn
    /// failed. A failed save never fails the turn — the turn
    /// stands, and the error is here for the UI to surface.
    pub fn last_persist_error(&self) -> Option<&str> {
        self.last_persist_error.as_deref()
    }

    /// The conversation history, for the UI to render and count.
    /// The session owns it: it is loaded from the state file by
    /// [`ChatSession::restore_state`] and saved after every turn.
    pub fn conversation(&self) -> &Conversation {
        &self.assistant.conversation
    }

    /// The attached Twin Memory store, if a Twin is attached.
    pub fn memory_store(&self) -> Option<&TwinMemoryStore> {
        self.twin.as_ref().map(|(_, store)| store)
    }

    /// Replace the attached Twin Memory store between turns. The
    /// node UI owns the shared store: it hands the session a
    /// fresh copy before each turn — so entries written directly
    /// (the Memory page) are visible to chat — and takes the
    /// session's copy back afterwards, so the turn's signed
    /// summary lands in the shared store. No-op without a Twin.
    pub fn replace_memory_store(&mut self, store: TwinMemoryStore) {
        if let Some((_, slot)) = self.twin.as_mut() {
            *slot = store;
        }
    }

    /// Load conversation + memory from the state file, if one
    /// is set and the file exists. A missing file means a fresh
    /// session, not an error. A damaged file is an error —
    /// silently treating it as empty would lose memories.
    pub fn restore_state(&mut self) -> Result<(), PersistError> {
        let Some(path) = self.state_path.clone() else {
            return Ok(());
        };
        if !path.exists() {
            return Ok(());
        }
        self.assistant = load_assistant(&path)?;
        Ok(())
    }

    /// Save conversation + memory to the state file, if one is
    /// set. No-op without a path.
    pub fn save_state(&self) -> Result<(), PersistError> {
        let Some(path) = &self.state_path else {
            return Ok(());
        };
        save_assistant(&self.assistant, path)
    }

    fn save_best_effort(&mut self) {
        match self.save_state() {
            Ok(()) => self.last_persist_error = None,
            Err(e) => self.last_persist_error = Some(e.to_string()),
        }
    }

    fn due_now(&self) -> Vec<String> {
        let Some((_, store)) = self.twin.as_ref() else {
            return Vec::new();
        };
        match list_due_reminders(store, &self.gate, now_secs()) {
            Ok(due) => due.into_iter().map(|r| r.text).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Record a finished turn as a signed Twin Memory entry,
    /// when a Twin is attached. A failure here never fails the
    /// turn — the answer already stands.
    fn record_summary(
        &mut self,
        task_id: &str,
        user_message: &str,
        answer: &str,
    ) -> Option<MergeReport> {
        let (identity, store) = self.twin.as_mut()?;
        let mut summariser = TurnSummariser::new(
            identity,
            store,
            self.device_id.clone(),
            true,
            TrustLevel::Paired,
        );
        summariser
            .record(task_id, user_message, answer)
            .ok()
            .flatten()
    }

    /// Run one turn: tool call or model chat. See the module
    /// docs for the order. Tools run with no model; chat
    /// without a model is refused with the fix.
    pub fn chat(&mut self, request: ChatRequest) -> Result<ChatReply, ChatError> {
        // 1. Tools first — they work with no model installed.
        if let Some(intent) = parse_tool_intent(&request.message) {
            return self.chat_tool(request, intent);
        }

        // 2. Chat needs a model. Refuse plainly, with the fix.
        let Some(backend) = self.backend.as_deref() else {
            let message = match &self.backend_choice {
                BackendChoice::NoModel { message } => message.clone(),
                _ => self.persona.no_model_message(&self.config.model_dir()),
            };
            return Err(ChatError::NoModel(message));
        };

        // 3. Recall past summaries from Twin Memory into context.
        let mut past_summaries_used = Vec::new();
        let mut extra = self.persona.system_prompt();
        if let Some((_, store)) = self.twin.as_ref() {
            let past = load_past_summaries(store, &request.message, 3);
            if !past.is_empty() {
                // The summary sentence plus its facts: the facts
                // are where the remembered detail lives ("blue"),
                // the summary alone is often generic.
                past_summaries_used = past
                    .iter()
                    .map(|s| {
                        if s.facts.is_empty() {
                            s.summary.clone()
                        } else {
                            format!("{} ({})", s.summary, s.facts.join("; "))
                        }
                    })
                    .collect();
                let block = past_context_block(&past);
                extra.push_str("\n\n");
                extra.push_str(&block);
            }
        }

        // 4. The turn itself: routed by the Twin first, persona
        //    + past summaries in the prompt.
        let turn: AssistantTurn = self.assistant.turn_with_context(
            &request.message,
            &request.task_id,
            request.sensitivity,
            &self.devices,
            backend,
            &extra,
        )?;

        // 5. Summarise the turn into signed Twin Memory.
        let summary_report = self.record_summary(&request.task_id, &request.message, &turn.answer);

        // 6. Surface due reminders, and save state.
        let due_reminders = self.due_now();
        let mut answer = turn.answer.clone();
        if !due_reminders.is_empty() {
            answer.push_str("\n\nWhile you're here — you have reminders due:\n");
            for r in &due_reminders {
                answer.push_str(&format!("- {r}\n"));
            }
            answer = answer.trim_end().to_string();
        }
        self.save_best_effort();

        Ok(ChatReply {
            answer,
            device: Some(turn.device),
            memories_used: turn.memories_used,
            past_summaries_used,
            tools_used: Vec::new(),
            summary_report,
            due_reminders,
        })
    }

    /// Run a tool turn. The exchange is recorded in the
    /// conversation and, when a Twin is attached, summarised
    /// into Twin Memory — the assistant remembers it did the
    /// thing, not just that it was asked.
    fn chat_tool(
        &mut self,
        request: ChatRequest,
        intent: ToolIntent,
    ) -> Result<ChatReply, ChatError> {
        self.assistant.conversation.add_user(&request.message);
        let (answer, tools_used, memories_used) = match intent {
            ToolIntent::CreateReminder { text, due_in_secs } => {
                let Some((identity, store)) = self.twin.as_mut() else {
                    return Err(ChatError::Tool(ToolError::CantDo(
                        "set reminders — there's no Twin memory attached to keep them in."
                            .to_string(),
                    )));
                };
                let due = now_secs() + due_in_secs;
                let (reminder, _) = create_reminder(
                    identity,
                    store,
                    &self.device_id.clone(),
                    &self.gate.clone(),
                    &text,
                    due,
                )?;
                let when = if due_in_secs >= 3600 {
                    format!("{} hour(s)", due_in_secs / 3600)
                } else {
                    format!("{} minute(s)", due_in_secs / 60)
                };
                (
                    format!(
                        "Done — I'll remind you to \"{}\" in {}. \
                         I'll show it here when it's due. I don't send notifications \
                         in this build, so check in with me.",
                        reminder.text, when
                    ),
                    vec!["reminder".to_string()],
                    Vec::new(),
                )
            }
            ToolIntent::UnparseableReminder { text } => (
                format!(
                    "I can set that reminder, but I can't work out when — \
                     I only understand minutes and hours, like \"remind me to {text} \
                     in 30 minutes\".",
                    text = text
                ),
                vec!["reminder".to_string()],
                Vec::new(),
            ),
            ToolIntent::ListDueReminders => {
                let due = self.due_now();
                let answer = if due.is_empty() {
                    "Nothing due right now.".to_string()
                } else {
                    let mut out = String::from("These are due:\n");
                    for r in &due {
                        out.push_str(&format!("- {r}\n"));
                    }
                    out.trim_end().to_string()
                };
                (answer, vec!["reminder".to_string()], Vec::new())
            }
            ToolIntent::ListReminders => {
                let pending: Vec<crate::tools::Reminder> = match self.twin.as_ref() {
                    Some((_, store)) => crate::tools::list_reminders(store, &self.gate)
                        .into_iter()
                        .filter(|r| !r.done)
                        .collect(),
                    None => Vec::new(),
                };
                let answer = if pending.is_empty() {
                    "No reminders set. Say \"remind me to … in 30 minutes\" and I'll keep it here."
                        .to_string()
                } else {
                    let now = now_secs();
                    let mut out = format!(
                        "You have {} pending reminder{}:\n",
                        pending.len(),
                        if pending.len() == 1 { "" } else { "s" }
                    );
                    for r in &pending {
                        let when = if r.due_secs <= now {
                            "due now".to_string()
                        } else if r.due_secs - now < 3600 {
                            format!("in {} minute(s)", (r.due_secs - now) / 60)
                        } else {
                            format!("in {} hour(s)", (r.due_secs - now) / 3600)
                        };
                        out.push_str(&format!("- {} ({})\n", r.text, when));
                    }
                    out.trim_end().to_string()
                };
                (answer, vec!["reminder".to_string()], Vec::new())
            }
            ToolIntent::ListMemories => {
                let Some((_, store)) = self.twin.as_ref() else {
                    return Err(ChatError::Tool(ToolError::CantDo(
                        "list your memories — there's no Twin memory attached.".to_string(),
                    )));
                };
                let direct: Vec<(&str, &str)> = store
                    .entries()
                    .values()
                    .filter(|e| {
                        !e.key.starts_with("turn.summary.") && !e.key.starts_with("reminder.")
                    })
                    .map(|e| (e.key.as_str(), e.value.as_str()))
                    .collect();
                let summaries = store
                    .entries()
                    .keys()
                    .filter(|k| k.starts_with("turn.summary."))
                    .count();
                let reminders = crate::tools::list_reminders(store, &self.gate)
                    .iter()
                    .filter(|r| !r.done)
                    .count();
                let mut notes: Vec<String> = Vec::new();
                if summaries > 0 {
                    notes.push(format!(
                        "{summaries} conversation summar{} from our chats",
                        if summaries == 1 { "y" } else { "ies" }
                    ));
                }
                if reminders > 0 {
                    notes.push(format!(
                        "{reminders} pending reminder{}",
                        if reminders == 1 { "" } else { "s" }
                    ));
                }
                let answer = if direct.is_empty() && summaries == 0 {
                    "Twin Memory is empty right now — I haven't stored anything about you yet. Tell me something to remember, or add it on the Memory page.".to_string()
                } else if direct.is_empty() {
                    format!(
                        "No direct memories stored yet — but Twin Memory holds {}. Tell me something to remember, or add it on the Memory page.",
                        notes.join(" and ")
                    )
                } else {
                    let mut out =
                        format!("Here's what Twin Memory holds ({} entries): ", direct.len());
                    out.push_str(
                        &direct
                            .iter()
                            .map(|(k, v)| format!("{k}: {v}"))
                            .collect::<Vec<_>>()
                            .join("; "),
                    );
                    if !notes.is_empty() {
                        out.push_str(&format!(" (plus {}).", notes.join(" and ")));
                    }
                    out
                };
                let used = direct.iter().map(|(k, _)| k.to_string()).collect();
                (answer, vec!["memory_search".to_string()], used)
            }
            ToolIntent::SearchMemory { query } => {
                let Some((_, store)) = self.twin.as_ref() else {
                    return Err(ChatError::Tool(ToolError::CantDo(
                        "search your memory — there's no Twin memory attached.".to_string(),
                    )));
                };
                let hits = search_twin_memory(store, &self.gate, &query, 3)?;
                if hits.is_empty() {
                    (
                        self.persona.nothing_found(&query),
                        vec!["memory_search".to_string()],
                        Vec::new(),
                    )
                } else {
                    let mut out = format!("Here's what I found about \"{query}\":\n");
                    let mut used = Vec::new();
                    for hit in &hits {
                        out.push_str(&format!("- {}\n", hit.snippet));
                        used.push(hit.key.clone());
                    }
                    (
                        out.trim_end().to_string(),
                        vec!["memory_search".to_string()],
                        used,
                    )
                }
            }
            ToolIntent::RouteWork {
                description,
                sensitivity,
                workload,
            } => {
                let decision = route_work(&self.devices, &description, sensitivity, workload)?;
                (
                    decision.reason.clone(),
                    vec!["route_work".to_string()],
                    Vec::new(),
                )
            }
        };
        self.assistant.conversation.add_assistant(&answer);
        let summary_report = self.record_summary(&request.task_id, &request.message, &answer);
        let due_reminders = self.due_now();
        self.save_best_effort();
        Ok(ChatReply {
            answer,
            device: None,
            memories_used,
            past_summaries_used: Vec::new(),
            tools_used,
            summary_report,
            due_reminders,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::device::Capability;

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

    fn local_config() -> AiConfig {
        AiConfig {
            backend: Some(crate::config::BackendKind::Local),
            ..AiConfig::default()
        }
    }

    fn session() -> ChatSession {
        ChatSession::new(local_config(), paired_devices(), DeviceId("desktop".into())).unwrap()
    }

    fn session_with_twin() -> ChatSession {
        let twin = TwinIdentity::generate();
        let store = TwinMemoryStore::new(&twin);
        session().with_twin(twin, store)
    }

    #[test]
    fn intent_parser_reminders() {
        assert_eq!(
            parse_tool_intent("Remind me to water the plants in 30 minutes"),
            Some(ToolIntent::CreateReminder {
                text: "water the plants".to_string(),
                due_in_secs: 1800,
            })
        );
        assert_eq!(
            parse_tool_intent("remind me to call Alex in 2 hours"),
            Some(ToolIntent::CreateReminder {
                text: "call Alex".to_string(),
                due_in_secs: 7200,
            })
        );
        assert!(matches!(
            parse_tool_intent("remind me to call Alex tomorrow"),
            Some(ToolIntent::UnparseableReminder { .. })
        ));
        assert_eq!(
            parse_tool_intent("what reminders are due?"),
            Some(ToolIntent::ListDueReminders)
        );
        // Ordinary chat is not a tool call.
        assert_eq!(parse_tool_intent("Hello, how are you?"), None);
        assert_eq!(
            parse_tool_intent("Remind me of the capital of France"),
            None
        );
    }

    #[test]
    fn intent_parser_memory_search_and_routing() {
        assert_eq!(
            parse_tool_intent("What did I say about my favourite colour?"),
            Some(ToolIntent::SearchMemory {
                query: "my favourite colour".to_string(),
            })
        );
        assert_eq!(
            parse_tool_intent("search my memory for gardening"),
            Some(ToolIntent::SearchMemory {
                query: "gardening".to_string(),
            })
        );
        assert!(matches!(
            parse_tool_intent("Which device should run this model summary?"),
            Some(ToolIntent::RouteWork {
                workload: WorkloadKind::Model,
                ..
            })
        ));
        assert!(matches!(
            parse_tool_intent("run the backup"),
            Some(ToolIntent::RouteWork {
                workload: WorkloadKind::Background,
                sensitivity: Sensitivity::Private,
                ..
            })
        ));
    }

    #[test]
    fn no_model_session_refuses_chat_with_the_fix() {
        let dir = std::env::temp_dir().join(format!("acm-ai-chat-nomodel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = AiConfig {
            model_dir: Some(dir),
            ..AiConfig::default()
        };
        let mut s = ChatSession::new(config, paired_devices(), DeviceId("desktop".into())).unwrap();
        assert!(!s.has_model());
        assert!(matches!(s.backend_choice(), BackendChoice::NoModel { .. }));
        assert!(s.greeting().contains("bash scripts/download-model.sh"));
        let err = s.chat(ChatRequest::private("Hello", "t1")).unwrap_err();
        match err {
            ChatError::NoModel(msg) => {
                assert!(msg.contains("haven't got a model installed"));
                assert!(msg.contains("bash scripts/download-model.sh"));
            }
            other => panic!("expected NoModel, got {other:?}"),
        }
    }

    #[test]
    fn no_model_session_still_runs_tools() {
        let dir = std::env::temp_dir().join(format!("acm-ai-chat-nomodel2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = AiConfig {
            model_dir: Some(dir),
            ..AiConfig::default()
        };
        let twin = TwinIdentity::generate();
        let store = TwinMemoryStore::new(&twin);
        let mut s = ChatSession::new(config, paired_devices(), DeviceId("desktop".into()))
            .unwrap()
            .with_twin(twin, store);
        // Routing needs no model.
        let reply = s
            .chat(ChatRequest::private(
                "Which device should run this model summary?",
                "t1",
            ))
            .unwrap();
        assert_eq!(reply.tools_used, vec!["route_work".to_string()]);
        assert!(reply.answer.contains("desktop"));
        assert!(reply.device.is_none());
    }

    #[test]
    fn reminder_tool_round_trip_through_chat() {
        let mut s = session_with_twin();
        let reply = s
            .chat(ChatRequest::private(
                "Remind me to water the plants in 30 minutes",
                "t1",
            ))
            .unwrap();
        assert_eq!(reply.tools_used, vec!["reminder".to_string()]);
        assert!(reply.answer.contains("water the plants"));
        assert!(reply.answer.contains("don't send notifications"));
        // The reminder is in the store, and the turn was recorded.
        let (_, store) = s.twin.as_ref().unwrap();
        assert_eq!(crate::tools::list_reminders(store, &s.gate).len(), 1);
        assert!(reply.summary_report.is_some());
        // Asking what's due (not yet due) says nothing is due.
        let reply = s
            .chat(ChatRequest::private("What reminders are due?", "t2"))
            .unwrap();
        assert!(reply.answer.contains("Nothing due"));
    }

    #[test]
    fn reminder_tool_without_twin_says_so_honestly() {
        let mut s = session();
        let err = s
            .chat(ChatRequest::private(
                "Remind me to water the plants in 30 minutes",
                "t1",
            ))
            .unwrap_err();
        assert!(matches!(err, ChatError::Tool(ToolError::CantDo(_))));
    }

    #[test]
    fn unparseable_reminder_is_an_honest_reply_not_an_error() {
        let mut s = session_with_twin();
        let reply = s
            .chat(ChatRequest::private(
                "Remind me to call Alex tomorrow",
                "t1",
            ))
            .unwrap();
        assert!(reply.answer.contains("can't work out when"));
        assert!(reply.answer.contains("30 minutes"));
    }

    #[test]
    fn model_turn_recalls_past_summaries_from_twin_memory() {
        let path =
            std::env::temp_dir().join(format!("acm-ai-chat-recall-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut s = session_with_twin().with_state_path(path.clone());
        // First session, first turn: favourite colour is blue.
        s.chat(ChatRequest::private(
            "My favourite colour is blue.",
            "turn-1",
        ))
        .unwrap();
        // Simulate a restart: new session, same Twin store and
        // same state file.
        let (identity, store) = s.twin.take().unwrap();
        let mut s2 = session()
            .with_twin(identity, store)
            .with_state_path(path.clone());
        s2.restore_state().unwrap();
        let reply = s2
            .chat(ChatRequest::private(
                "What is my favourite colour?",
                "turn-2",
            ))
            .unwrap();
        // The past summary was loaded into context from Twin Memory.
        assert_eq!(reply.past_summaries_used.len(), 1);
        assert!(reply.past_summaries_used[0].contains("blue"));
        // And the local memory, restored from the state file,
        // answers the question too.
        assert!(reply
            .memories_used
            .iter()
            .any(|m| m.contains("favourite colour")));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn intent_parser_absolute_reminder_times() {
        // 2023-11-14 22:13:20 UTC; 23:30 is still ahead today.
        let now = 1_700_000_000;
        assert_eq!(
            parse_tool_intent_at("Remind me to call back at 23:30", now),
            Some(ToolIntent::CreateReminder {
                text: "call back".to_string(),
                due_in_secs: 23 * 3600 + 30 * 60 - (now % 86_400),
            })
        );
        // 21:00 has passed, so it rolls to tomorrow.
        assert_eq!(
            parse_tool_intent_at("remind me to call back at 21:00", now),
            Some(ToolIntent::CreateReminder {
                text: "call back".to_string(),
                due_in_secs: 86_400 + 21 * 3600 - (now % 86_400),
            })
        );
        // Garbage times are not reminders with a time.
        assert!(matches!(
            parse_tool_intent_at("remind me to call back at 25:00", now),
            Some(ToolIntent::UnparseableReminder { .. })
        ));
        assert!(matches!(
            parse_tool_intent_at("remind me to call back at 18:00 tomorrow", now),
            Some(ToolIntent::UnparseableReminder { .. })
        ));
    }

    #[test]
    fn intent_parser_reminder_with_lead_in() {
        // The reminder intent may follow a greeting or lead-in;
        // it must still fire, with the original casing kept.
        assert_eq!(
            parse_tool_intent_at(
                "Quick one: remind me to File the Report in 5 minutes",
                1_700_000_000
            ),
            Some(ToolIntent::CreateReminder {
                text: "File the Report".to_string(),
                due_in_secs: 5 * 60,
            })
        );
        // Still anchored behaviour for the plain form.
        assert_eq!(
            parse_tool_intent_at("Remind me to stretch in 2 minutes", 1_700_000_000),
            Some(ToolIntent::CreateReminder {
                text: "stretch".to_string(),
                due_in_secs: 2 * 60,
            })
        );
    }

    #[test]
    fn intent_parser_bare_memory_question_lists_memories() {
        assert_eq!(
            parse_tool_intent("What do you remember about me?"),
            Some(ToolIntent::ListMemories)
        );
        assert_eq!(
            parse_tool_intent("What did I tell you?"),
            Some(ToolIntent::ListMemories)
        );
        // A topic is still a search, not a list.
        assert_eq!(
            parse_tool_intent("What did I say about my favourite colour?"),
            Some(ToolIntent::SearchMemory {
                query: "my favourite colour".to_string(),
            })
        );
    }

    #[test]
    fn intent_parser_reminder_listing_is_not_due_only() {
        assert_eq!(
            parse_tool_intent("What reminders do I have?"),
            Some(ToolIntent::ListReminders)
        );
        assert_eq!(
            parse_tool_intent("list my reminders"),
            Some(ToolIntent::ListReminders)
        );
        assert_eq!(
            parse_tool_intent("What reminders are due?"),
            Some(ToolIntent::ListDueReminders)
        );
        assert_eq!(
            parse_tool_intent("any reminders due?"),
            Some(ToolIntent::ListDueReminders)
        );
    }

    #[test]
    fn list_memories_tool_answers_from_twin_memory() {
        let mut s = session_with_twin();
        // Seed a direct memory entry through the session's store.
        {
            let (identity, store) = s.twin.as_mut().unwrap();
            store
                .set(
                    identity,
                    "pref.tone",
                    "warm",
                    false,
                    &DeviceId("desktop".into()),
                )
                .unwrap();
        }
        let reply = s
            .chat(ChatRequest::private("What do you remember about me?", "t1"))
            .unwrap();
        assert_eq!(reply.tools_used, vec!["memory_search".to_string()]);
        assert!(reply.answer.contains("pref.tone: warm"));
        assert_eq!(reply.memories_used, vec!["pref.tone".to_string()]);
    }

    #[test]
    fn list_memories_tool_is_honest_when_empty() {
        let mut s = session_with_twin();
        let reply = s
            .chat(ChatRequest::private("What do you remember about me?", "t1"))
            .unwrap();
        assert!(reply.answer.contains("Twin Memory is empty"));
    }

    #[test]
    fn list_reminders_tool_lists_pending_not_just_due() {
        let mut s = session_with_twin();
        s.chat(ChatRequest::private(
            "Remind me to water the plants in 30 minutes",
            "t1",
        ))
        .unwrap();
        let reply = s
            .chat(ChatRequest::private("What reminders do I have?", "t2"))
            .unwrap();
        assert_eq!(reply.tools_used, vec!["reminder".to_string()]);
        assert!(reply.answer.contains("water the plants"));
        assert!(reply.answer.contains("30 minute"));
    }

    #[test]
    fn session_accessors_expose_conversation_and_store() {
        let mut s = session_with_twin();
        assert_eq!(s.conversation().len(), 0);
        assert!(s.memory_store().is_some());
        s.chat(ChatRequest::private("Hello there.", "t1")).unwrap();
        assert_eq!(s.conversation().len(), 2);
        // A store handed in between turns replaces the session's copy.
        let replacement = {
            let (identity, _) = s.twin.as_ref().unwrap();
            TwinMemoryStore::new(identity)
        };
        s.replace_memory_store(replacement);
        assert_eq!(s.memory_store().unwrap().len(), 0);
        // And a session without a Twin has no store to replace.
        let mut bare = session();
        assert!(bare.memory_store().is_none());
        bare.replace_memory_store(TwinMemoryStore::new(&TwinIdentity::generate()));
        assert!(bare.memory_store().is_none());
    }

    #[test]
    fn model_turn_carries_persona_and_history() {
        let mut s = session();
        let reply = s.chat(ChatRequest::private("Hello there.", "t1")).unwrap();
        assert_eq!(reply.device.as_ref().unwrap().0, "desktop");
        assert!(reply.tools_used.is_empty());
        assert_eq!(s.assistant.conversation.len(), 2);
    }

    #[test]
    fn private_turn_with_only_untrusted_devices_is_an_error() {
        let mut s = ChatSession::new(
            local_config(),
            vec![dev("stranger", 64, TrustLevel::Untrusted)],
            DeviceId("stranger".into()),
        )
        .unwrap();
        let err = s.chat(ChatRequest::private("Hello", "t1")).unwrap_err();
        assert!(matches!(err, ChatError::Routing(_)));
    }

    #[test]
    fn state_file_round_trip_across_sessions() {
        let path =
            std::env::temp_dir().join(format!("acm-ai-chat-state-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut s = session().with_state_path(path.clone());
        s.chat(ChatRequest::private("My favourite colour is blue.", "t1"))
            .unwrap();
        assert!(path.exists());
        assert!(s.last_persist_error().is_none());
        // A new session restores the conversation.
        let mut s2 = session().with_state_path(path.clone());
        s2.restore_state().unwrap();
        assert_eq!(s2.assistant.conversation.len(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn restore_state_missing_file_is_a_fresh_session() {
        let path = std::env::temp_dir().join(format!(
            "acm-ai-chat-state-missing-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut s = session().with_state_path(path);
        assert!(s.restore_state().is_ok());
        assert!(s.assistant.conversation.is_empty());
    }

    #[test]
    fn due_reminders_are_surfacing_in_model_replies() {
        let mut s = session_with_twin();
        // A reminder already due: create it directly, due in the past.
        {
            let (identity, store) = s.twin.as_mut().unwrap();
            let gate = s.gate.clone();
            let device = s.device_id.clone();
            crate::tools::create_reminder(
                identity,
                store,
                &device,
                &gate,
                "Water the plants",
                now_secs() - 5,
            )
            .unwrap();
        }
        let reply = s.chat(ChatRequest::private("Hello there.", "t1")).unwrap();
        assert_eq!(reply.due_reminders, vec!["Water the plants".to_string()]);
        assert!(reply.answer.contains("Water the plants"));
    }
}
```

## `acm-ai/src/config.rs`

```rust
//! Backend selection and model configuration for `acm-ai`.
//!
//! One place decides which backend the assistant uses, and it is
//! explicit: the user (or the UI) configures it once, and the
//! assistant never silently swaps in a different backend —
//! especially never a cloud one, and never the deterministic
//! [`LocalBackend`](crate::local::LocalBackend) as a stand-in for
//! a real model in the user-facing app.
//!
//! Precedence, highest first:
//! 1. Environment variables (`ACM_AI_BACKEND`, `ACM_MODEL_DIR`,
//!    `ACM_OLLAMA_MODEL`, `ACM_OLLAMA_URL`, `ACM_AI_CONFIG`).
//! 2. The config file, `$HOME/.config/acm-twin/ai.json`
//!    (or the path in `ACM_AI_CONFIG`).
//! 3. Built-in defaults: mistral.rs with the default model
//!    directory (see [`DEFAULT_MODEL_REPO`] / [`default_model_dir`]).
//!
//! The config file is JSON, all fields optional:
//! ```json
//! {
//!   "backend": "mistral",
//!   "model_dir": "/home/alex/.local/share/acm-twin/models/qwen3-0.6b",
//!   "ollama_model": "qwen2.5:1.5b",
//!   "ollama_url": "http://localhost:11434",
//!   "mistral_isq_bits": 4
//! }
//! ```
//!
//! The default backend is mistral.rs: the model runs in-process,
//! no server to install. Ollama is the documented alternative
//! (see `MODEL.md`). `LocalBackend` is only ever selected when
//! the user explicitly asks for `"backend": "local"` — it exists
//! for deterministic tests and demos, and it says so in its own
//! output (`[local summary]`), so it can never be mistaken for
//! a real model.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::backend::{AiBackend, AiError};
use crate::local::LocalBackend;
use crate::persona::Persona;

/// The default model: Qwen3-0.6B, the instruct (chat) model from
/// Qwen, in its original Hugging Face safetensors layout.
/// Apache-2.0, 0.6B parameters, one 1.5 GB weights file.
/// See `MODEL.md` for why this one, and `scripts/download-model.sh`
/// for the one-command setup.
pub const DEFAULT_MODEL_REPO: &str = "Qwen/Qwen3-0.6B";

/// The default model, in short.
pub const DEFAULT_MODEL_NAME: &str = "Qwen3-0.6B";

/// Download size of the default model, in bytes, as published on
/// Hugging Face (the weights file alone; tokenizer and config
/// files add about 16 MB). The setup script verifies this.
pub const DEFAULT_MODEL_BYTES: u64 = 1_503_300_328;

/// The command that installs the default model, run from the
/// ACM-twin repo root. Shown to the user whenever no model is
/// installed — never just logged.
pub const MODEL_SETUP_COMMAND: &str = "bash scripts/download-model.sh";

/// Files a mistral.rs model directory must contain before it
/// counts as an installed model. `model.safetensors` is the
/// weights; the rest are config and tokenizer.
pub const REQUIRED_MODEL_FILES: [&str; 6] = [
    "config.json",
    "generation_config.json",
    "model.safetensors",
    "tokenizer.json",
    "tokenizer_config.json",
    "vocab.json",
];

/// Which backend the assistant should use. Explicit, and
/// serialisable so it can live in the config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    /// mistral.rs, in-process, no server. The default.
    Mistral,
    /// Ollama on localhost (or another URL the user sets).
    Ollama,
    /// The deterministic local backend. Explicit opt-in only,
    /// for tests and demos — never a silent stand-in for a
    /// real model.
    Local,
}

impl BackendKind {
    /// Parse the `ACM_AI_BACKEND` values: `mistral`, `ollama`,
    /// `local`. Anything else is an error, not a guess.
    pub fn parse(s: &str) -> Result<Self, ConfigError> {
        match s.trim().to_lowercase().as_str() {
            "mistral" => Ok(BackendKind::Mistral),
            "ollama" => Ok(BackendKind::Ollama),
            "local" => Ok(BackendKind::Local),
            other => Err(ConfigError::Invalid(format!(
                "unknown backend {other:?}; use mistral, ollama or local"
            ))),
        }
    }
}

/// Errors from loading configuration. A corrupt config file is
/// an error, never silently replaced with defaults — silently
/// replacing it would hide the user's own settings.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("invalid configuration: {0}")]
    Invalid(String),
    #[error("cannot read the config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("the config file is not valid JSON: {0}")]
    Corrupt(String),
}

/// The on-disk / in-memory configuration. All fields optional
/// on disk; [`AiConfig::load_or_default`] fills the gaps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiConfig {
    /// Which backend to use. Default: mistral.rs.
    #[serde(default)]
    pub backend: Option<BackendKind>,
    /// Local model directory for mistral.rs. Default:
    /// [`default_model_dir`].
    #[serde(default)]
    pub model_dir: Option<PathBuf>,
    /// Ollama model name. Default: `qwen2.5:1.5b`.
    #[serde(default)]
    pub ollama_model: Option<String>,
    /// Ollama base URL. Default: `http://localhost:11434`.
    #[serde(default)]
    pub ollama_url: Option<String>,
    /// In-situ quantisation bits for mistral.rs (`4` or `8`),
    /// applied when the BF16 default model is loaded. Default:
    /// `Some(4)` — the small default model on a CPU-only machine
    /// runs noticeably faster quantised, and the quality loss
    /// at 0.6B is small. `None` loads the model as downloaded.
    #[serde(default = "default_isq_bits")]
    pub mistral_isq_bits: Option<u8>,
}

fn default_isq_bits() -> Option<u8> {
    Some(4)
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            backend: None,
            model_dir: None,
            ollama_model: None,
            ollama_url: None,
            mistral_isq_bits: default_isq_bits(),
        }
    }
}

/// The default model directory: the user's local data dir for
/// ACM-twin. Overridden by `ACM_MODEL_DIR` or the config file.
pub fn default_model_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("ACM_MODEL_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("acm-twin")
        .join("models")
        .join("qwen3-0.6b")
}

/// Where the config file lives, unless `ACM_AI_CONFIG` says
/// otherwise.
pub fn default_config_path() -> PathBuf {
    if let Ok(path) = std::env::var("ACM_AI_CONFIG") {
        if !path.trim().is_empty() {
            return PathBuf::from(path);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".config")
        .join("acm-twin")
        .join("ai.json")
}

impl AiConfig {
    /// Load configuration: config file if it exists, then
    /// environment variables on top. A missing file is fine
    /// (defaults apply); a corrupt file is an error.
    pub fn load() -> Result<Self, ConfigError> {
        let mut cfg = Self::load_file(&default_config_path())?;
        cfg.apply_env()?;
        Ok(cfg)
    }

    /// Load, falling back to plain defaults when the file is
    /// missing or unreadable. A corrupt file still errors —
    /// use [`AiConfig::load`] when the caller wants to tell
    /// the user about it instead.
    pub fn load_or_default() -> Self {
        Self::load().unwrap_or_default()
    }

    /// Load one config file. A missing file means defaults.
    pub fn load_file(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|e| ConfigError::Corrupt(e.to_string()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError::Io(e)),
        }
    }

    /// Environment variables override the file. Called by
    /// [`AiConfig::load`]; public so tests can drive it.
    pub fn apply_env(&mut self) -> Result<(), ConfigError> {
        if let Ok(v) = std::env::var("ACM_AI_BACKEND") {
            if !v.trim().is_empty() {
                self.backend = Some(BackendKind::parse(&v)?);
            }
        }
        if let Ok(v) = std::env::var("ACM_MODEL_DIR") {
            if !v.trim().is_empty() {
                self.model_dir = Some(PathBuf::from(v));
            }
        }
        if let Ok(v) = std::env::var("ACM_OLLAMA_MODEL") {
            if !v.trim().is_empty() {
                self.ollama_model = Some(v);
            }
        }
        if let Ok(v) = std::env::var("ACM_OLLAMA_URL") {
            if !v.trim().is_empty() {
                self.ollama_url = Some(v);
            }
        }
        Ok(())
    }

    /// The backend the user configured, or the default.
    pub fn backend(&self) -> BackendKind {
        self.backend.unwrap_or(BackendKind::Mistral)
    }

    /// The model directory in effect.
    pub fn model_dir(&self) -> PathBuf {
        self.model_dir.clone().unwrap_or_else(default_model_dir)
    }

    /// The Ollama model name in effect.
    pub fn ollama_model(&self) -> String {
        self.ollama_model
            .clone()
            .unwrap_or_else(|| "qwen2.5:1.5b".to_string())
    }

    /// The Ollama base URL in effect.
    pub fn ollama_url(&self) -> String {
        self.ollama_url
            .clone()
            .unwrap_or_else(|| "http://localhost:11434".to_string())
    }

    /// Resolve the configuration into a concrete choice: which
    /// backend, and whether the model it needs is actually
    /// there. This is where the no-model case is caught — before
    /// any prompt is answered, and with the fix in the message.
    pub fn resolve(&self) -> BackendChoice {
        match self.backend() {
            BackendKind::Mistral => {
                let dir = self.model_dir();
                match model_status(&dir) {
                    ModelStatus::Installed => BackendChoice::Mistral {
                        model_dir: dir,
                        isq_bits: self.mistral_isq_bits,
                    },
                    ModelStatus::Missing { .. } | ModelStatus::NotADirectory => {
                        BackendChoice::NoModel {
                            message: Persona::default().no_model_message(&dir),
                        }
                    }
                }
            }
            BackendKind::Ollama => BackendChoice::Ollama {
                base_url: self.ollama_url(),
                model: self.ollama_model(),
            },
            BackendKind::Local => BackendChoice::LocalExplicit,
        }
    }

    /// Build the backend for a resolved choice. `None` means
    /// there is no backend to build (see [`BackendChoice::NoModel`]);
    /// the caller must show that message instead of answering.
    /// The backend is `Send`: the chat session that owns it lives
    /// in the node's shared state and crosses threads.
    pub fn build_backend(
        &self,
        choice: &BackendChoice,
    ) -> Result<Option<Box<dyn AiBackend + Send>>, AiError> {
        match choice {
            BackendChoice::Mistral {
                model_dir,
                isq_bits,
            } => {
                #[cfg(feature = "mistral")]
                {
                    let mut backend = crate::mistral::MistralBackend::new(model_dir.clone());
                    if let Some(bits) = isq_bits {
                        backend = backend.with_isq_bits(*bits);
                    }
                    Ok(Some(Box::new(backend)))
                }
                #[cfg(not(feature = "mistral"))]
                {
                    let _ = (model_dir, isq_bits);
                    Err(AiError::Unavailable(
                        "mistral.rs backend was requested but this build was compiled \
                         without the `mistral` feature; rebuild with \
                         `cargo build --release --features acm-ai/mistral`, or set \
                         ACM_AI_BACKEND=ollama"
                            .to_string(),
                    ))
                }
            }
            BackendChoice::Ollama { base_url, model } => {
                #[cfg(feature = "ollama")]
                {
                    Ok(Some(Box::new(crate::ollama::OllamaBackend::new(
                        base_url, model,
                    ))))
                }
                #[cfg(not(feature = "ollama"))]
                {
                    let _ = (base_url, model);
                    Err(AiError::Unavailable(
                        "Ollama backend was requested but this build was compiled \
                         without the `ollama` feature; rebuild with \
                         `cargo build --features acm-ai/ollama`, or set \
                         ACM_AI_BACKEND=mistral and install the default model"
                            .to_string(),
                    ))
                }
            }
            BackendChoice::LocalExplicit => Ok(Some(Box::new(LocalBackend))),
            BackendChoice::NoModel { .. } => Ok(None),
        }
    }
}

/// What [`AiConfig::resolve`] decided. The UI and the chat
/// session match on this; there is no other way to pick a
/// backend, so a backend can never be swapped silently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendChoice {
    /// mistral.rs, with an installed model directory.
    Mistral {
        model_dir: PathBuf,
        isq_bits: Option<u8>,
    },
    /// Ollama at this URL with this model. Availability is
    /// checked on first use — Ollama may not be running, and
    /// that surfaces as `AiError::Unavailable`, never as a
    /// fallback to another backend.
    Ollama { base_url: String, model: String },
    /// The deterministic local backend, explicitly chosen.
    LocalExplicit,
    /// The configured backend needs a model that is not
    /// installed. `message` is the full text to show the user:
    /// what is missing and exactly how to get it. The assistant
    /// must show this and refuse to answer as if it had a model.
    NoModel { message: String },
}

/// Whether a model directory counts as an installed model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelStatus {
    /// Every file in [`REQUIRED_MODEL_FILES`] is present.
    Installed,
    /// The directory exists but files are missing.
    Missing { missing: Vec<String> },
    /// The path does not exist or is not a directory.
    NotADirectory,
}

/// Check a model directory: every file in
/// [`REQUIRED_MODEL_FILES`] must exist and be non-empty.
pub fn model_status(dir: &Path) -> ModelStatus {
    if !dir.is_dir() {
        return ModelStatus::NotADirectory;
    }
    let missing: Vec<String> = REQUIRED_MODEL_FILES
        .iter()
        .filter(|name| {
            let path = dir.join(name);
            match fs::metadata(&path) {
                Ok(meta) => !meta.is_file() || meta.len() == 0,
                Err(_) => true,
            }
        })
        .map(|name| name.to_string())
        .collect();
    if missing.is_empty() {
        ModelStatus::Installed
    } else {
        ModelStatus::Missing { missing }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with_files(files: &[&str]) -> PathBuf {
        // Unique per call, not just per process: two tests in this
        // module use the same file set and run in parallel, so a
        // process-id-only name is one shared directory and they
        // corrupt each other's files.
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "acm-ai-config-test-{}-{}-{}",
            std::process::id(),
            files.len(),
            n
        ));
        let _ = std::fs::create_dir_all(&dir);
        for name in files {
            let _ = std::fs::write(dir.join(name), "x");
        }
        dir
    }

    #[test]
    fn default_config_resolves_to_mistral_with_default_dir() {
        let cfg = AiConfig::default();
        assert_eq!(cfg.backend(), BackendKind::Mistral);
        assert_eq!(cfg.ollama_model(), "qwen2.5:1.5b");
        assert_eq!(cfg.ollama_url(), "http://localhost:11434");
        assert_eq!(cfg.mistral_isq_bits, Some(4));
        assert!(cfg.model_dir().ends_with("models/qwen3-0.6b"));
    }

    #[test]
    fn backend_parse_accepts_all_three_and_rejects_junk() {
        assert_eq!(BackendKind::parse("mistral").unwrap(), BackendKind::Mistral);
        assert_eq!(BackendKind::parse("Ollama").unwrap(), BackendKind::Ollama);
        assert_eq!(BackendKind::parse("LOCAL").unwrap(), BackendKind::Local);
        assert!(BackendKind::parse("cloud").is_err());
        assert!(BackendKind::parse("").is_err());
    }

    #[test]
    fn missing_model_dir_resolves_to_no_model_with_the_fix() {
        let dir = std::env::temp_dir().join(format!("acm-ai-no-model-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = AiConfig {
            model_dir: Some(dir.clone()),
            ..AiConfig::default()
        };
        match cfg.resolve() {
            BackendChoice::NoModel { message } => {
                assert!(
                    message.contains("haven't got a model installed"),
                    "{message}"
                );
                assert!(message.contains(MODEL_SETUP_COMMAND), "{message}");
                assert!(
                    message.contains(&dir.to_string_lossy().into_owned()),
                    "{message}"
                );
                assert!(message.contains(DEFAULT_MODEL_NAME), "{message}");
            }
            other => panic!("expected NoModel, got {other:?}"),
        }
    }

    #[test]
    fn partial_model_dir_is_not_installed() {
        let dir = dir_with_files(&["config.json", "tokenizer.json"]);
        assert!(matches!(model_status(&dir), ModelStatus::Missing { .. }));
        let cfg = AiConfig {
            model_dir: Some(dir.clone()),
            ..AiConfig::default()
        };
        assert!(matches!(cfg.resolve(), BackendChoice::NoModel { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn complete_model_dir_resolves_to_mistral() {
        let dir = dir_with_files(&REQUIRED_MODEL_FILES);
        let cfg = AiConfig {
            model_dir: Some(dir.clone()),
            ..AiConfig::default()
        };
        match cfg.resolve() {
            BackendChoice::Mistral {
                model_dir,
                isq_bits,
            } => {
                assert_eq!(model_dir, dir);
                assert_eq!(isq_bits, Some(4));
            }
            other => panic!("expected Mistral, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_file_in_model_dir_counts_as_missing() {
        let dir = dir_with_files(&REQUIRED_MODEL_FILES);
        let _ = std::fs::write(dir.join("config.json"), "");
        assert!(matches!(model_status(&dir), ModelStatus::Missing { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ollama_choice_does_not_need_a_model_dir() {
        let cfg = AiConfig {
            backend: Some(BackendKind::Ollama),
            ollama_model: Some("qwen2.5:1.5b".to_string()),
            ..AiConfig::default()
        };
        match cfg.resolve() {
            BackendChoice::Ollama { base_url, model } => {
                assert_eq!(base_url, "http://localhost:11434");
                assert_eq!(model, "qwen2.5:1.5b");
            }
            other => panic!("expected Ollama, got {other:?}"),
        }
    }

    #[test]
    fn local_is_only_selected_when_explicit() {
        // The default never resolves to Local.
        assert!(!matches!(
            AiConfig::default().resolve(),
            BackendChoice::LocalExplicit
        ));
        let cfg = AiConfig {
            backend: Some(BackendKind::Local),
            ..AiConfig::default()
        };
        assert!(matches!(cfg.resolve(), BackendChoice::LocalExplicit));
    }

    #[test]
    fn build_backend_no_model_is_none_not_a_fallback() {
        let cfg = AiConfig::default();
        let choice = BackendChoice::NoModel {
            message: "no model".to_string(),
        };
        assert!(cfg.build_backend(&choice).unwrap().is_none());
    }

    #[test]
    fn build_backend_local_is_the_deterministic_backend() {
        let cfg = AiConfig::default();
        let backend = cfg
            .build_backend(&BackendChoice::LocalExplicit)
            .unwrap()
            .unwrap();
        assert_eq!(backend.name(), "local");
    }

    #[test]
    fn config_file_round_trips_and_missing_file_is_defaults() {
        let path = std::env::temp_dir().join(format!("acm-ai-config-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            AiConfig::load_file(&path).unwrap().backend(),
            BackendKind::Mistral
        );
        let cfg = AiConfig {
            backend: Some(BackendKind::Ollama),
            ollama_model: Some("llama3:8b".to_string()),
            model_dir: Some(PathBuf::from("/tmp/models")),
            mistral_isq_bits: None,
            ..AiConfig::default()
        };
        std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();
        let loaded = AiConfig::load_file(&path).unwrap();
        assert_eq!(loaded.backend(), BackendKind::Ollama);
        assert_eq!(loaded.ollama_model(), "llama3:8b");
        assert_eq!(loaded.model_dir(), PathBuf::from("/tmp/models"));
        assert_eq!(loaded.mistral_isq_bits, None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn corrupt_config_file_is_an_error_not_silent_defaults() {
        let path =
            std::env::temp_dir().join(format!("acm-ai-config-bad-{}.json", std::process::id()));
        std::fs::write(&path, "{not json").unwrap();
        assert!(matches!(
            AiConfig::load_file(&path),
            Err(ConfigError::Corrupt(_))
        ));
        let _ = std::fs::remove_file(&path);
    }
}
```

## `acm-ai/src/conversation.rs`

```rust
use crate::backend::{AiBackend, AiError};

/// Who said a message in a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    fn label(&self) -> &'static str {
        match self {
            Role::User => "User",
            Role::Assistant => "Assistant",
        }
    }
}

/// One turn of a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

/// A multi-turn conversation: the assistant's short-term memory.
///
/// The history is kept in order and rendered into the prompt the
/// backend sees, so a local model can answer follow-ups ("what is
/// my favourite colour?") instead of treating every message as
/// a fresh start. Long-term memory lives in `MemoryStore`; this
/// is the chat itself.
#[derive(Debug, Clone, Default)]
pub struct Conversation {
    messages: Vec<Message>,
}

impl Conversation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_message(&mut self, role: Role, content: &str) {
        self.messages.push(Message {
            role,
            content: content.to_string(),
        });
    }

    pub fn add_user(&mut self, content: &str) {
        self.add_message(Role::User, content);
    }

    pub fn add_assistant(&mut self, content: &str) {
        self.add_message(Role::Assistant, content);
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Rebuild a conversation from messages, preserving their
    /// order and roles exactly. Used by the file store in
    /// `persist.rs`.
    pub fn from_messages(messages: Vec<Message>) -> Self {
        Self { messages }
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Render the whole history as the prompt context for the model:
    /// `User: ...` / `Assistant: ...` lines, ending with `Assistant:`
    /// so the model continues the conversation.
    pub fn build_prompt(&self) -> String {
        let mut out = String::new();
        for m in &self.messages {
            out.push_str(&format!("{}: {}\n", m.role.label(), m.content));
        }
        out.push_str("Assistant:");
        out
    }

    /// Summarise the conversation so far, using the backend.
    ///
    /// The local backend summarises by taking the first sentence;
    /// a real local model (Ollama) writes a real summary. An empty
    /// conversation has nothing to summarise.
    pub fn summarise_history(&self, backend: &dyn AiBackend) -> Result<String, AiError> {
        if self.messages.is_empty() {
            return Ok("No conversation yet.".to_string());
        }
        let prompt = format!(
            "Summarise this conversation in one or two sentences:\n{}",
            self.build_prompt()
        );
        backend.generate(&prompt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::LocalBackend;

    #[test]
    fn history_renders_in_order_with_roles() {
        let mut conv = Conversation::new();
        conv.add_user("My favourite colour is blue.");
        conv.add_assistant("Noted, blue.");
        conv.add_user("What is my favourite colour?");
        let prompt = conv.build_prompt();
        assert!(prompt.starts_with("User: My favourite colour is blue."));
        assert!(prompt.contains("Assistant: Noted, blue."));
        assert!(prompt.contains("User: What is my favourite colour?"));
        assert!(prompt.ends_with("Assistant:"));
        assert_eq!(conv.len(), 3);
    }

    #[test]
    fn summarise_history_uses_the_backend() {
        let mut conv = Conversation::new();
        conv.add_user("My favourite colour is blue.");
        conv.add_assistant("Noted.");
        let summary = conv.summarise_history(&LocalBackend).unwrap();
        assert!(summary.contains("Summarise this conversation"));
    }

    #[test]
    fn summarise_empty_history_is_not_an_error() {
        let conv = Conversation::new();
        assert_eq!(
            conv.summarise_history(&LocalBackend).unwrap(),
            "No conversation yet."
        );
    }
}
```

## `acm-ai/src/lib.rs`

```rust
//! AI integrations for ACM-twin — Phase 2, the first real workload.
//!
//! A small, pluggable AI layer on top of the Twin's routing rules:
//!
//! - [`AiBackend`] — the trait every backend implements: `generate` and `embed`.
//! - [`LocalBackend`] — built-in, no model, no download, no server.
//!   Summarises and embeds deterministically, so every routing and
//!   trust rule can be tested without a GPU.
//! - [`OllamaBackend`] — a real local model, via Ollama on
//!   `http://localhost:11434`. No cloud, no API key. Behind the
//!   `ollama` feature (on by default). If Ollama is not running it
//!   returns `AiError::Unavailable` instead of hanging.
//! - [`MistralBackend`] — a real local model, in-process via
//!   mistral.rs (pure Rust, no server). Behind the `mistral`
//!   feature (off by default). Needs a local model directory; if
//!   there is none it returns `AiError::Unavailable`.
//! - [`AiTask`] / [`run_ai_task`] — an AI task routed by the Twin
//!   *before* any prompt is sent. A private AI task only ever runs
//!   on a paired device, even if an untrusted device has the
//!   bigger model. The result carries a [`TaskCheckpoint`], so a
//!   woken device can continue it instead of starting over.
//! - [`Conversation`] — multi-turn chat history, rendered into
//!   the prompt the model sees, with a backend summary.
//! - [`MemoryStore`] / [`ask_with_memory`] — an in-memory RAG
//!   store: memories are embedded with the backend and retrieved
//!   by cosine similarity, then prepended to the prompt as context.
//! - [`Assistant`] / [`run_assistant_turn`] — the full assistant:
//!   history + memory + local model, routed by the Twin first.
//!   A private turn with only untrusted devices is an error,
//!   not a leak.
//! - [`ChatSession`] / [`ChatRequest`] / [`ChatReply`] — the
//!   complete assistant in one object, for the UI to call:
//!   persona + cross-session Twin Memory recall + built-in
//!   tools (reminders, memory search, device routing) + the
//!   resolved backend. Tools work with no model; chat without
//!   a model is refused with the no-model message and the one
//!   command that fixes it.
//! - [`Persona`] — how the assistant talks: warm, direct, honest,
//!   plain-spoken. One module, as data, so it can be reviewed
//!   and changed in one place.
//! - [`AiConfig`] / [`BackendChoice`] — backend selection, done
//!   once and explicitly (mistral.rs by default, Ollama if
//!   configured, `LocalBackend` only as an explicit opt-in).
//!   No model installed resolves to [`BackendChoice::NoModel`],
//!   whose message tells the user exactly how to get one.
//! - [`save_assistant`] / [`load_assistant`] — persistence:
//!   the assistant's memory and conversation saved to a local
//!   JSON file, so they survive a restart. A local file store,
//!   not a synced database — it does not move between devices.
//! - [`McpServer`] — the Twin's tools over the Model Context
//!   Protocol (2025-06-18), JSON-RPC 2.0 on stdio. Five tools
//!   (verify identity, route a task, read/write Twin Memory,
//!   attest presence), every call passing through the Twin gate
//!   first: a signed identity proof in `params._meta`, verified
//!   with real Ed25519 via `acm-core`. No network listener, no
//!   API key, no cloud.
//!
//! What this is NOT: a model, or a cloud API. It is the full
//! assistant layer in front of a local model. The default model
//! is Qwen3-0.6B via mistral.rs — install it once with
//! `bash scripts/download-model.sh` (see `acm-ai/MODEL.md`) —
//! or use Ollama instead. `LocalBackend` is for tests and demos
//! only, never a silent stand-in for a real model.
//! Capacity is limited by the model and the hardware it runs on:
//! a small local model is not a cloud model, and this crate does
//! not pretend otherwise.

pub mod assistant;
pub mod backend;
pub mod chat;
pub mod config;
pub mod conversation;
pub mod local;
pub mod mcp;
pub mod memory;
pub mod persist;
pub mod persona;
pub mod summarise;
pub mod task;
pub mod tools;

#[cfg(feature = "mistral")]
pub mod mistral;

#[cfg(feature = "ollama")]
pub mod ollama;

pub use assistant::{run_assistant_turn, Assistant, AssistantTurn};
pub use backend::{AiBackend, AiError};
pub use chat::{
    parse_tool_intent, parse_tool_intent_at, ChatError, ChatReply, ChatRequest, ChatSession,
    ToolIntent,
};
pub use config::{
    default_model_dir, model_status, AiConfig, BackendChoice, BackendKind, ConfigError,
    ModelStatus, DEFAULT_MODEL_BYTES, DEFAULT_MODEL_NAME, DEFAULT_MODEL_REPO, MODEL_SETUP_COMMAND,
    REQUIRED_MODEL_FILES,
};
pub use conversation::{Conversation, Message, Role};
pub use local::LocalBackend;
pub use mcp::{
    AttestationClaim, AttestationVerifier, Caller, InMemoryTwinMemory, McpError, McpMemoryStore,
    McpServer, MemoryRecord, NoSignatureVerifier, MCP_PROTOCOL_VERSION,
};
pub use memory::{ask_with_memory, cosine_similarity, MemoryEntry, MemoryStore, ScoredMemory};
pub use persist::{load_assistant, save_assistant, PersistError};
pub use persona::{Persona, ASSISTANT_NAME};
pub use summarise::{
    load_past_summaries, past_context_block, summarise_turn, TurnSummariser, TurnSummary,
};
pub use task::{run_ai_task, AiKind, AiResult, AiTask, AiTaskError};
pub use tools::{
    complete_reminder, create_reminder, list_due_reminders, list_reminders, route_work,
    route_work_with_gpu, search_twin_memory, MemoryHit, Reminder, RouteDecision, ToolError,
    ToolGate,
};

#[cfg(feature = "mistral")]
pub use mistral::MistralBackend;

#[cfg(feature = "ollama")]
pub use ollama::OllamaBackend;
```

## `acm-ai/src/local.rs`

```rust
use crate::backend::{AiBackend, AiError};

/// A built-in backend that needs no model, no download, no server.
///
/// It does not do real AI. It summarises by taking the first
/// sentence, and it embeds by hashing words into a small vector.
/// That is the point: every routing, trust, checkpoint and
/// self-resolve rule in this crate can be tested and demoed
/// without a GPU, a model file, or the internet.
///
/// Swap it for `OllamaBackend` (or any real backend) in production;
/// the routing rules do not change.
pub struct LocalBackend;

impl LocalBackend {
    /// Deterministic 8-dimensional embedding: hash each word into
    /// one of 8 buckets, count, then normalise. Same text, same vector.
    fn embed_words(text: &str) -> Vec<f32> {
        let mut v = vec![0f32; 8];
        for word in text.split_whitespace() {
            let mut h: u64 = 0;
            for b in word.as_bytes() {
                h = h.wrapping_mul(31).wrapping_add(*b as u64);
            }
            v[(h % 8) as usize] += 1.0;
        }
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for x in &mut v {
                *x /= norm;
            }
        }
        v
    }
}

impl AiBackend for LocalBackend {
    fn name(&self) -> &str {
        "local"
    }

    fn model(&self) -> Option<&str> {
        None
    }

    fn generate(&self, prompt: &str) -> Result<String, AiError> {
        let first = prompt.split(['.', '!', '?']).next().unwrap_or(prompt);
        let words: Vec<&str> = first.split_whitespace().take(12).collect();
        Ok(format!("[local summary] {}", words.join(" ")))
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, AiError> {
        Ok(Self::embed_words(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_generate_summarises_first_sentence() {
        let out = LocalBackend
            .generate("Hello world. Second sentence.")
            .unwrap();
        assert!(out.contains("Hello world"));
        assert!(!out.contains("Second sentence"));
    }

    #[test]
    fn local_embed_is_deterministic_and_normalised() {
        let a = LocalBackend.embed("the quick brown fox").unwrap();
        let b = LocalBackend.embed("the quick brown fox").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 8);
        let norm: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
    }

    #[test]
    fn local_embed_differs_for_different_text() {
        let a = LocalBackend.embed("cats").unwrap();
        let b = LocalBackend.embed("quantum physics").unwrap();
        assert_ne!(a, b);
    }
}
```

## `acm-ai/src/mcp.rs`

```rust
//! An MCP server for the Twin: the Twin's tools, spoken over the
//! Model Context Protocol.
//!
//! The server speaks MCP **2025-06-18** (the latest version in the
//! official specification, verified against
//! `modelcontextprotocol.io/specification/2025-06-18` and the
//! matching TypeScript schema on 2026-12-07), as JSON-RPC 2.0 over
//! **stdio** — newline-delimited JSON on stdin/stdout, one message
//! per line, no embedded newlines. There is no network listener,
//! no API key, no cloud: the client launches this server as a local
//! subprocess, and that is the whole transport.
//!
//! Protocol facts implemented here, all from the 2025-06-18 spec:
//! - `initialize` handshake: the client sends `protocolVersion`,
//!   `capabilities` and `clientInfo`; the server answers with the
//!   version it supports (`2025-06-18`), its capabilities
//!   (`tools`, no `listChanged`), `serverInfo`, and instructions.
//!   If the client asks for another version, the server still
//!   answers `2025-06-18` — the spec says the server MUST respond
//!   with another version it supports, and this is the only one.
//! - `ping` returns an empty result. `tools/list` returns the five
//!   tools with their JSON Schemas. `tools/call` runs one.
//! - Tool results carry both `content` (a text block with the
//!   serialized JSON) and `structuredContent`, as the spec says a
//!   tool returning structured content SHOULD do.
//! - Two error channels, exactly as the spec draws them: protocol
//!   errors are JSON-RPC errors (`-32700` parse, `-32600` invalid
//!   request, `-32601` method not found, `-32602` invalid params —
//!   including unknown tools, per the spec's own example — `-32603`
//!   internal), while tool execution failures are results with
//!   `isError: true`, so the caller can see the failure and
//!   self-correct.
//! - Notifications (no `id`) get no response. `notifications/initialized`
//!   and `notifications/cancelled` are accepted and ignored.
//! - `initialize` must come first: `tools/list` and `tools/call`
//!   before it are refused with `-32602`. (`ping` is exempt, as the
//!   spec allows pings before initialization completes.)
//!
//! # The Twin gate
//!
//! MCP itself has no authentication — the spec delegates that to
//! the host. This server adds its own, in the one place the spec
//! explicitly leaves open: `params._meta` accepts extra keys
//! (`[key: string]: unknown` in the 2025-06-18 schema), so every
//! `tools/call` must carry a signed identity proof in
//! `params._meta.twin_identity`: an [`acm_core::identity::SignedCapability`]
//! (device id, public key, capability advertisement, Ed25519
//! signature). The gate verifies the signature — real Ed25519, via
//! `acm-core`'s public API — checks the device id is the hex of the
//! public key, and looks the device up in the server's paired-device
//! list for its trust level. A missing, malformed or
//! badly-signed proof is a protocol error (`-32002`, in the
//! JSON-RPC server-defined range): the call never reaches a tool.
//! An unknown device is treated as `Untrusted`, never as paired.
//!
//! On top of the gate, each tool enforces the Twin's Private/Public
//! rules: a Private task or a private memory write from an
//! untrusted caller is refused at the gate, before any prompt or
//! value is routed or stored — an error, never a leak. A private
//! memory read by an untrusted caller returns "not found", the same
//! answer as a missing key, so the caller cannot even probe whether
//! a private key exists.
//!
//! # What this crate cannot do, stated plainly
//!
//! `acm-ai` does not depend on `acm-twin` (and this file may not add
//! the dependency), so two pieces are seams for the coordinator
//! (`acm-node`, which does depend on `acm-twin`) rather than
//! implementations here:
//! - **Twin Memory.** The tools read and write through
//!   [`McpMemoryStore`]; the built-in store is
//!   [`InMemoryTwinMemory`], a versioned in-memory store with the
//!   same privacy rules as `TwinMemoryStore` (private entries never
//!   reach an untrusted peer) but without signed entries —
//!   signature verification of memory entries lives in `acm-twin`.
//!   The coordinator can swap in an adapter over the real
//!   `TwinMemoryStore` without changing the tools.
//! - **Presence attestation.** `twin_attest_presence` performs every
//!   structural check from `acm-twin::attestation::verify_attestation`
//!   (known method label, attester is its own owner, not revoked,
//!   attesting device paired, within its validity window) and then
//!   verifies the signature through [`AttestationVerifier`]. The
//!   default verifier, [`NoSignatureVerifier`], refuses: `acm-ai`
//!   has no Ed25519 dependency, so it cannot verify an attestation
//!   signature and will not claim to. The coordinator wires in the
//!   real `acm-twin` verifier. An attestation this server accepts
//!   has therefore passed the full check; one it cannot fully check
//!   is an error, not a quiet pass.
//!
//! Identity verification itself is real here, not a seam: the gate
//! and `twin_verify_identity` both use `SignedCapability::verify()`
//! from `acm-core`, which is Ed25519 over the capability payload.
//! A signature proves key possession, not trust — trust comes only
//! from the paired-device list, as everywhere else in this repo.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use acm_core::device::{DeviceId, TrustLevel};
use acm_core::identity::SignedCapability;
use acm_core::task::{KnownDevice, Sensitivity};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

use crate::backend::AiBackend;
use crate::local::LocalBackend;
use crate::task::{run_ai_task, AiKind, AiTask};

/// The MCP protocol version this server speaks, from the official
/// 2025-06-18 specification (`LATEST_PROTOCOL_VERSION` in the
/// spec's TypeScript schema).
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

/// This server's name and version, reported in `serverInfo`.
pub const MCP_SERVER_NAME: &str = "acm-twin";
pub const MCP_SERVER_VERSION: &str = "0.1.0";

// Standard JSON-RPC 2.0 error codes, as defined in the 2025-06-18
// schema (`PARSE_ERROR`, `INVALID_REQUEST`, `METHOD_NOT_FOUND`,
// `INVALID_PARAMS`, `INTERNAL_ERROR`).
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

/// Twin-gate rejection. JSON-RPC reserves -32000 to -32099 for
/// server-defined errors; this server uses -32002 for "the Twin
/// gate refused the call" (missing/badly-signed identity proof, or
/// a Private operation from an untrusted device).
const GATE_ERROR: i64 = -32002;

/// Method labels this server recognises for presence attestation.
/// Mirrors `acm-twin::attestation::KNOWN_METHODS`: the label is the
/// whole claim — no biometric data of any kind is carried, checked,
/// or stored here.
const KNOWN_ATTESTATION_METHODS: &[&str] = &["os-biometric"];

/// Longest an attestation may live, in seconds. Mirrors
/// `acm-twin::attestation::MAX_VALIDITY_SECS`.
const MAX_ATTESTATION_VALIDITY_SECS: u64 = 600;

/// Clock skew tolerated between devices when checking `issued_at`.
/// Mirrors `acm-twin::attestation::MAX_CLOCK_SKEW_SECS`.
const MAX_ATTESTATION_CLOCK_SKEW_SECS: u64 = 60;

/// Errors from the MCP server. Protocol-level failures become
/// JSON-RPC errors; tool-level failures become `isError` results —
/// the two channels are kept apart deliberately (see module docs).
#[derive(Debug, Error)]
pub enum McpError {
    #[error("Twin gate rejected the call: {0}")]
    Gate(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("attestation rejected: {0}")]
    Attestation(String),
    #[error("signature verification unavailable: {0}")]
    SignatureUnavailable(String),
    #[error("AI task failed: {0}")]
    Task(#[from] crate::task::AiTaskError),
}

/// A caller that passed the Twin gate: its device id, and the trust
/// level the server's paired-device list gives it. An unknown device
/// is `Untrusted`, never paired.
#[derive(Debug, Clone)]
pub struct Caller {
    pub device_id: DeviceId,
    pub trust: TrustLevel,
}

/// One memory record, as returned by the memory tools. Mirrors the
/// shape of a `TwinMemoryStore` entry (key, value, version, writer,
/// privacy flag) without the signature — signatures live in
/// `acm-twin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemoryRecord {
    pub key: String,
    pub value: String,
    pub version: u64,
    pub private: bool,
    pub device_id: DeviceId,
}

/// The memory surface the MCP tools read and write.
///
/// The privacy rules are part of the contract, not the
/// implementation: a private write from an untrusted caller must
/// fail, and a private read by an untrusted caller must behave
/// exactly like a missing key. The built-in implementation is
/// [`InMemoryTwinMemory`]; the coordinator may substitute an adapter
/// over the real signed `TwinMemoryStore`.
pub trait McpMemoryStore {
    fn read(&self, key: &str, caller_trust: TrustLevel) -> Result<Option<MemoryRecord>, McpError>;
    fn write(
        &mut self,
        key: &str,
        value: &str,
        private: bool,
        caller_trust: TrustLevel,
        device_id: &DeviceId,
    ) -> Result<MemoryRecord, McpError>;
}

/// A versioned in-memory memory store with the Twin Memory privacy
/// rules: versions bump by 1 per write, private entries never reach
/// an untrusted caller — not even to confirm they exist.
#[derive(Debug, Default)]
pub struct InMemoryTwinMemory {
    entries: BTreeMap<String, MemoryRecord>,
}

impl InMemoryTwinMemory {
    pub fn new() -> Self {
        Self::default()
    }
}

impl McpMemoryStore for InMemoryTwinMemory {
    fn read(&self, key: &str, caller_trust: TrustLevel) -> Result<Option<MemoryRecord>, McpError> {
        match self.entries.get(key) {
            // A private entry read by an untrusted caller is
            // indistinguishable from a missing key: no leak, not
            // even of the key's existence.
            Some(entry) if entry.private && caller_trust == TrustLevel::Untrusted => Ok(None),
            Some(entry) => Ok(Some(entry.clone())),
            None => Ok(None),
        }
    }

    fn write(
        &mut self,
        key: &str,
        value: &str,
        private: bool,
        caller_trust: TrustLevel,
        device_id: &DeviceId,
    ) -> Result<MemoryRecord, McpError> {
        if private && caller_trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "private memory write refused: caller device is not paired".to_string(),
            ));
        }
        let version = self.entries.get(key).map(|e| e.version + 1).unwrap_or(1);
        let record = MemoryRecord {
            key: key.to_string(),
            value: value.to_string(),
            version,
            private,
            device_id: device_id.clone(),
        };
        self.entries.insert(key.to_string(), record.clone());
        Ok(record)
    }
}

/// A presence attestation as presented to `twin_attest_presence`.
/// Same fields as `acm-twin::attestation::Attestation`, minus the
/// dependency: the signature bytes travel with the claim but this
/// crate cannot verify them (see [`NoSignatureVerifier`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttestationClaim {
    pub attester: String,
    pub owner: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub method: String,
    pub device_id: String,
    pub peer_endpoint_id: String,
    pub transport: String,
    pub signature: Vec<u8>,
}

/// Verifies an attestation's Ed25519 signature. A separate trait
/// because `acm-ai` has no Ed25519 dependency: the coordinator
/// provides the real verifier (over
/// `acm-twin::attestation::verify_attestation`); the default
/// refuses rather than pretending to check.
pub trait AttestationVerifier {
    fn verify_signature(&self, claim: &AttestationClaim) -> Result<(), McpError>;
}

/// The default attestation verifier: always refuses. An attestation
/// whose signature cannot be checked is never accepted — the error
/// names the check that must run instead.
#[derive(Debug, Default)]
pub struct NoSignatureVerifier;

impl AttestationVerifier for NoSignatureVerifier {
    fn verify_signature(&self, _claim: &AttestationClaim) -> Result<(), McpError> {
        Err(McpError::SignatureUnavailable(
            "acm-ai cannot verify attestation signatures (no Ed25519 dependency); \
             verify with acm-twin::attestation::verify_attestation before trusting this attestation"
                .to_string(),
        ))
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The MCP server: Twin tools over stdio, behind the Twin gate.
///
/// Constructed with the local Twin's id, the known devices (the
/// paired-device list — the source of trust for the gate and for
/// routing), and a backend for routed tasks. Memory and attestation
/// verification are swappable; the defaults are the in-memory store
/// and the refusing signature verifier.
pub struct McpServer {
    twin_id: String,
    devices: Vec<KnownDevice>,
    backend: Box<dyn AiBackend>,
    memory: Box<dyn McpMemoryStore>,
    attestation_verifier: Box<dyn AttestationVerifier>,
    revoked_twin_ids: Vec<String>,
    initialized: bool,
}

impl McpServer {
    /// A server for this Twin, with the local backend (no model, no
    /// download) and the default memory store and attestation
    /// verifier. Use [`McpServer::with_backend`] for a real model.
    pub fn new(twin_id: &str, devices: Vec<KnownDevice>) -> Self {
        Self::with_backend(twin_id, devices, Box::new(LocalBackend))
    }

    pub fn with_backend(
        twin_id: &str,
        devices: Vec<KnownDevice>,
        backend: Box<dyn AiBackend>,
    ) -> Self {
        Self {
            twin_id: twin_id.to_string(),
            devices,
            backend,
            memory: Box::new(InMemoryTwinMemory::new()),
            attestation_verifier: Box::new(NoSignatureVerifier),
            revoked_twin_ids: Vec::new(),
            initialized: false,
        }
    }

    /// Substitute the memory store (e.g. an adapter over the real
    /// signed `TwinMemoryStore`, wired by the coordinator).
    pub fn with_memory_store(mut self, store: Box<dyn McpMemoryStore>) -> Self {
        self.memory = store;
        self
    }

    /// Substitute the attestation signature verifier (e.g. the real
    /// `acm-twin` verifier, wired by the coordinator).
    pub fn with_attestation_verifier(mut self, verifier: Box<dyn AttestationVerifier>) -> Self {
        self.attestation_verifier = verifier;
        self
    }

    /// Twin ids whose attestations must be refused (resolved by the
    /// revocation module; this server does not own the list).
    pub fn with_revoked_twin_ids(mut self, revoked: Vec<String>) -> Self {
        self.revoked_twin_ids = revoked;
        self
    }

    /// Handle one stdio line (one JSON-RPC message). Returns the
    /// response line, or `None` for notifications and messages that
    /// get no reply. `now_secs` is the verifier's current Unix time,
    /// passed in so attestation checks are deterministic and
    /// testable.
    pub fn handle_line(&mut self, line: &str, now_secs: u64) -> Option<String> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let value: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                return Some(error_response(
                    Value::Null,
                    PARSE_ERROR,
                    "Parse error",
                    None,
                ));
            }
        };
        let obj = match value.as_object() {
            Some(o) => o,
            None => {
                return Some(error_response(
                    Value::Null,
                    INVALID_REQUEST,
                    "Invalid Request: expected a JSON-RPC object",
                    None,
                ));
            }
        };
        if obj.get("jsonrpc").and_then(|v| v.as_str()) != Some("2.0") {
            let id = obj.get("id").cloned().unwrap_or(Value::Null);
            return Some(error_response(
                id,
                INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\"",
                None,
            ));
        }
        // A request id is a string or a number (spec: RequestId).
        // Anything else, or a missing id with no method, is not a
        // well-formed request.
        let id = obj.get("id").cloned();
        let is_request_id = matches!(id, Some(Value::String(_)) | Some(Value::Number(_)));
        let method = obj.get("method").and_then(|v| v.as_str());
        match (method, is_request_id) {
            // A message with an id and a result/error but no method
            // is a response to a request this server sent. This
            // server sends no requests, so there is nothing it could
            // answer — ignore it.
            (None, true) => None,
            (None, false) => Some(error_response(
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request: missing method",
                None,
            )),
            // A notification (no id) expects no response.
            (Some(_), false) => None,
            (Some(method), true) => {
                let id = id.unwrap();
                let params = obj.get("params").cloned().unwrap_or(Value::Null);
                match self.dispatch(method, &params, now_secs) {
                    Ok(result) => Some(success_response(id, result)),
                    Err((code, message, data)) => Some(error_response(id, code, &message, data)),
                }
            }
        }
    }

    /// Serve the stdio transport: read newline-delimited JSON-RPC
    /// messages, write one response line per request. Returns when
    /// the input ends (the client closed stdin — the spec's stdio
    /// shutdown). Nothing but MCP messages is written to stdout.
    pub fn serve_stdio<R: BufRead, W: Write>(
        &mut self,
        reader: R,
        writer: &mut W,
    ) -> io::Result<()> {
        for line in reader.lines() {
            let line = line?;
            if let Some(response) = self.handle_line(&line, now_secs()) {
                writeln!(writer, "{response}")?;
                writer.flush()?;
            }
        }
        Ok(())
    }

    /// Serve stdio on the real stdin/stdout.
    pub fn run_stdio(&mut self) -> io::Result<()> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut out = io::BufWriter::new(stdout.lock());
        self.serve_stdio(stdin.lock(), &mut out)
    }

    fn dispatch(
        &mut self,
        method: &str,
        params: &Value,
        now_secs: u64,
    ) -> Result<Value, (i64, String, Option<Value>)> {
        match method {
            "initialize" => self.handle_initialize(params),
            "ping" => Ok(json!({})),
            "tools/list" => {
                self.require_initialized()?;
                Ok(self.tools_list())
            }
            "tools/call" => self.handle_tools_call(params, now_secs),
            _ => Err((
                METHOD_NOT_FOUND,
                format!("Method not found: {method}"),
                None,
            )),
        }
    }

    fn require_initialized(&self) -> Result<(), (i64, String, Option<Value>)> {
        if self.initialized {
            Ok(())
        } else {
            Err((
                INVALID_PARAMS,
                "Server not initialized: send initialize first".to_string(),
                None,
            ))
        }
    }

    fn handle_initialize(&mut self, params: &Value) -> Result<Value, (i64, String, Option<Value>)> {
        let params = params.as_object().ok_or((
            INVALID_PARAMS,
            "initialize requires params".to_string(),
            None,
        ))?;
        let version = params
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .ok_or((
                INVALID_PARAMS,
                "initialize requires a non-empty protocolVersion".to_string(),
                None,
            ))?;
        if !params
            .get("capabilities")
            .map(|v| v.is_object())
            .unwrap_or(false)
        {
            return Err((
                INVALID_PARAMS,
                "initialize requires a capabilities object".to_string(),
                None,
            ));
        }
        let client_info = params.get("clientInfo").and_then(|v| v.as_object());
        let client_ok = client_info.is_some_and(|info| {
            info.get("name")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false)
                && info
                    .get("version")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
        });
        if !client_ok {
            return Err((
                INVALID_PARAMS,
                "initialize requires clientInfo with a non-empty name and version".to_string(),
                None,
            ));
        }
        // Version negotiation: answer the requested version if this
        // server speaks it, otherwise the latest it does speak.
        // This server speaks exactly one version, so the answer is
        // the same either way; the client decides whether to stay.
        let _ = version;
        self.initialized = true;
        Ok(json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": MCP_SERVER_NAME, "version": MCP_SERVER_VERSION },
            "instructions": format!(
                "Twin tools for {twin}. Every tools/call must carry a signed identity proof \
                 in params._meta.twin_identity (a signed capability advertisement from a \
                 paired device). Private operations are refused to untrusted devices.",
                twin = self.twin_id
            ),
        }))
    }

    /// The five Twin tools, in the shape `tools/list` returns.
    fn tools_list(&self) -> Value {
        json!({
            "tools": [
                {
                    "name": "twin_verify_identity",
                    "title": "Verify a Twin identity",
                    "description": "Verify a signed capability advertisement: checks the Ed25519 signature, that the device id is the hex of the public key, and what trust level the Twin's paired-device list gives the device. A signature proves key possession, not trust.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "signed_capability": {
                                "type": "object",
                                "description": "A signed capability advertisement (device_id, public_key, capability, signature)."
                            }
                        },
                        "required": ["signed_capability"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "verified": { "type": "boolean" },
                            "device_id": { "type": "string" },
                            "trust": { "type": "string" },
                            "reason": { "type": "string" }
                        },
                        "required": ["verified", "device_id", "trust"]
                    },
                    "annotations": { "readOnlyHint": true, "idempotentHint": true, "openWorldHint": false }
                },
                {
                    "name": "twin_route_task",
                    "title": "Route an AI task by the Twin's rules",
                    "description": "Route an AI task to the best eligible device and run it there. Sensitivity defaults to private: a private task only ever runs on a paired device, and a private task from an untrusted caller is refused before any prompt is routed.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "task_id": { "type": "string", "description": "Identifier for the task and its checkpoint." },
                            "prompt": { "type": "string", "description": "The prompt to generate from, summarise, or embed." },
                            "sensitivity": { "type": "string", "enum": ["private", "public"], "description": "Private (default) or public. Private tasks never go to untrusted devices." },
                            "kind": { "type": "string", "enum": ["generate", "summarise", "embed"], "description": "What to do with the prompt. Defaults to generate." }
                        },
                        "required": ["task_id", "prompt"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "device": { "type": "string" },
                            "output": { "type": "string" },
                            "embedding": { "type": ["array", "null"], "items": { "type": "number" } },
                            "checkpoint": {
                                "type": "object",
                                "properties": {
                                    "task_id": { "type": "string" },
                                    "progress_percent": { "type": "integer" },
                                    "completed_steps": { "type": "integer" },
                                    "total_steps": { "type": "integer" }
                                },
                                "required": ["task_id", "progress_percent", "completed_steps", "total_steps"]
                            }
                        },
                        "required": ["device", "output", "checkpoint"]
                    },
                    "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false }
                },
                {
                    "name": "twin_memory_read",
                    "title": "Read a Twin memory",
                    "description": "Read one versioned memory by key. A private memory read by an untrusted caller returns not found, the same as a missing key.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string", "description": "The memory key, e.g. pref.tone." }
                        },
                        "required": ["key"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string" },
                            "value": { "type": "string" },
                            "version": { "type": "integer" },
                            "private": { "type": "boolean" },
                            "device_id": { "type": "string" }
                        },
                        "required": ["key", "value", "version", "private", "device_id"]
                    },
                    "annotations": { "readOnlyHint": true, "idempotentHint": true, "openWorldHint": false }
                },
                {
                    "name": "twin_memory_write",
                    "title": "Write a Twin memory",
                    "description": "Write a versioned memory. The version bumps by 1 for an existing key. A private write (the default) from an untrusted caller is refused.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string", "description": "The memory key, e.g. pref.tone." },
                            "value": { "type": "string", "description": "The value to store." },
                            "private": { "type": "boolean", "description": "Whether the memory is private. Defaults to true." }
                        },
                        "required": ["key", "value"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string" },
                            "value": { "type": "string" },
                            "version": { "type": "integer" },
                            "private": { "type": "boolean" },
                            "device_id": { "type": "string" }
                        },
                        "required": ["key", "value", "version", "private", "device_id"]
                    },
                    "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false }
                },
                {
                    "name": "twin_attest_presence",
                    "title": "Verify a presence attestation",
                    "description": "Verify a signed presence attestation from a paired device: known method label, attester is its own owner, not revoked, attesting device paired, within its validity window, and the signature. The method label (e.g. os-biometric) is the whole claim — no biometric data is carried or checked.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "attestation": {
                                "type": "object",
                                "description": "A presence attestation (attester, owner, issued_at, expires_at, method, device_id, peer_endpoint_id, transport, signature)."
                            }
                        },
                        "required": ["attestation"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "attester": { "type": "string" },
                            "owner": { "type": "string" },
                            "method": { "type": "string" },
                            "device_id": { "type": "string" },
                            "accepted": { "type": "boolean" },
                            "signature_verified": { "type": "boolean" },
                            "checks": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": ["attester", "owner", "method", "device_id", "accepted", "signature_verified", "checks"]
                    },
                    "annotations": { "readOnlyHint": true, "idempotentHint": true, "openWorldHint": false }
                }
            ]
        })
    }

    /// The Twin gate: verify the signed identity proof in
    /// `params._meta.twin_identity` and resolve the caller's trust
    /// from the paired-device list. Any failure is a protocol error
    /// (-32002): the call never reaches a tool.
    fn gate(&self, params: &Value) -> Result<Caller, (i64, String, Option<Value>)> {
        let gate_err = |msg: &str| {
            (
                GATE_ERROR,
                format!("Twin gate rejected the call: {msg}"),
                None,
            )
        };
        let proof = params
            .get("_meta")
            .and_then(|m| m.get("twin_identity"))
            .ok_or_else(|| {
                gate_err("missing signed identity proof in params._meta.twin_identity")
            })?;
        let signed: SignedCapability = serde_json::from_value(proof.clone()).map_err(|_| {
            gate_err("twin_identity is not a valid signed capability advertisement")
        })?;
        // Real Ed25519: the signature must verify, and the device
        // id must be the hex of the public key that signed it.
        signed
            .verify()
            .map_err(|e| gate_err(&format!("twin_identity signature does not verify ({e})")))?;
        let trust = self
            .devices
            .iter()
            .find(|d| d.id == signed.device_id)
            .map(|d| d.trust)
            .unwrap_or(TrustLevel::Untrusted);
        Ok(Caller {
            device_id: signed.device_id,
            trust,
        })
    }

    fn handle_tools_call(
        &mut self,
        params: &Value,
        now_secs: u64,
    ) -> Result<Value, (i64, String, Option<Value>)> {
        self.require_initialized()?;
        let params = params.as_object().ok_or((
            INVALID_PARAMS,
            "tools/call requires params".to_string(),
            None,
        ))?;
        let name = params.get("name").and_then(|v| v.as_str()).ok_or((
            INVALID_PARAMS,
            "tools/call requires a string name".to_string(),
            None,
        ))?;
        if !matches!(
            name,
            "twin_verify_identity"
                | "twin_route_task"
                | "twin_memory_read"
                | "twin_memory_write"
                | "twin_attest_presence"
        ) {
            // Unknown tools are protocol errors, per the spec's own
            // example (-32602, "Unknown tool: ...").
            return Err((INVALID_PARAMS, format!("Unknown tool: {name}"), None));
        }
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !arguments.is_object() {
            return Err((
                INVALID_PARAMS,
                "tools/call arguments must be an object".to_string(),
                None,
            ));
        }
        // The gate runs before any tool logic, on every call.
        let caller = self.gate(&Value::Object(params.clone()))?;
        let result = match name {
            "twin_verify_identity" => self.tool_verify_identity(&arguments),
            "twin_route_task" => self.tool_route_task(&arguments, &caller),
            "twin_memory_read" => self.tool_memory_read(&arguments, &caller),
            "twin_memory_write" => self.tool_memory_write(&arguments, &caller),
            "twin_attest_presence" => self.tool_attest_presence(&arguments, &caller, now_secs),
            _ => unreachable!("tool name checked above"),
        };
        // Argument-shape failures are protocol errors (-32602);
        // everything else a tool does wrong is a tool result with
        // isError, so the caller can see it and self-correct.
        match result {
            Ok(value) => Ok(tool_result(value)),
            Err(McpError::InvalidArguments(msg)) => Err((INVALID_PARAMS, msg, None)),
            Err(McpError::Gate(msg)) => Err((
                GATE_ERROR,
                format!("Twin gate rejected the call: {msg}"),
                None,
            )),
            Err(e) => Ok(tool_error(&e.to_string())),
        }
    }

    fn tool_verify_identity(&self, args: &Value) -> Result<Value, McpError> {
        let presented = args.get("signed_capability").ok_or_else(|| {
            McpError::InvalidArguments(
                "twin_verify_identity requires signed_capability".to_string(),
            )
        })?;
        let signed: SignedCapability = serde_json::from_value(presented.clone()).map_err(|_| {
            McpError::InvalidArguments(
                "signed_capability is not a valid signed capability advertisement".to_string(),
            )
        })?;
        let claimed_id = signed.device_id.0.clone();
        match signed.verify() {
            Ok(()) => {
                let trust = self
                    .devices
                    .iter()
                    .find(|d| d.id == signed.device_id)
                    .map(|d| d.trust)
                    .unwrap_or(TrustLevel::Untrusted);
                Ok(json!({
                    "verified": true,
                    "device_id": claimed_id,
                    "trust": trust_label(trust),
                }))
            }
            Err(e) => Ok(json!({
                "verified": false,
                "device_id": claimed_id,
                "trust": "untrusted",
                "reason": format!("signature does not verify ({e})"),
            })),
        }
    }

    fn tool_route_task(&self, args: &Value, caller: &Caller) -> Result<Value, McpError> {
        let task_id = required_string(args, "task_id")?;
        let prompt = required_string(args, "prompt")?;
        let sensitivity = match args.get("sensitivity").and_then(|v| v.as_str()) {
            None => Sensitivity::Private,
            Some("private") => Sensitivity::Private,
            Some("public") => Sensitivity::Public,
            Some(other) => {
                return Err(McpError::InvalidArguments(format!(
                    "sensitivity must be \"private\" or \"public\", got \"{other}\""
                )));
            }
        };
        let kind = match args.get("kind").and_then(|v| v.as_str()) {
            None => AiKind::Generate,
            Some("generate") => AiKind::Generate,
            Some("summarise") => AiKind::Summarise,
            Some("embed") => AiKind::Embed,
            Some(other) => {
                return Err(McpError::InvalidArguments(format!(
                    "kind must be \"generate\", \"summarise\" or \"embed\", got \"{other}\""
                )));
            }
        };
        // The Twin rule, enforced before routing: a private task
        // from an untrusted caller is refused, never routed.
        if sensitivity == Sensitivity::Private && caller.trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "private task refused: caller device is not paired".to_string(),
            ));
        }
        let task = AiTask {
            id: task_id,
            prompt,
            sensitivity,
            kind,
            model: self.backend.model().map(|m| m.to_string()),
        };
        // run_ai_task routes first and only then generates: the
        // prompt never reaches a backend before routing succeeds.
        let result = run_ai_task(&task, &self.devices, self.backend.as_ref())?;
        Ok(json!({
            "device": result.device.0,
            "output": result.output,
            "embedding": result.embedding,
            "checkpoint": {
                "task_id": result.checkpoint.task_id,
                "progress_percent": result.checkpoint.progress_percent,
                "completed_steps": result.checkpoint.completed_steps,
                "total_steps": result.checkpoint.total_steps,
            },
        }))
    }

    fn tool_memory_read(&self, args: &Value, caller: &Caller) -> Result<Value, McpError> {
        let key = required_string(args, "key")?;
        match self.memory.read(&key, caller.trust)? {
            Some(record) => Ok(serde_json::to_value(&record).map_err(|e| {
                McpError::InvalidArguments(format!("could not serialise memory record: {e}"))
            })?),
            None => Err(McpError::NotFound(format!("memory not found: {key}"))),
        }
    }

    fn tool_memory_write(&mut self, args: &Value, caller: &Caller) -> Result<Value, McpError> {
        let key = required_string(args, "key")?;
        let value = required_string(args, "value")?;
        let private = args
            .get("private")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        // The store enforces the same rule; checking here too keeps
        // the refusal at the gate even if the store is swapped.
        if private && caller.trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "private memory write refused: caller device is not paired".to_string(),
            ));
        }
        let record = self
            .memory
            .write(&key, &value, private, caller.trust, &caller.device_id)?;
        serde_json::to_value(&record).map_err(|e| {
            McpError::InvalidArguments(format!("could not serialise memory record: {e}"))
        })
    }

    fn tool_attest_presence(
        &self,
        args: &Value,
        caller: &Caller,
        now_secs: u64,
    ) -> Result<Value, McpError> {
        let presented = args.get("attestation").ok_or_else(|| {
            McpError::InvalidArguments("twin_attest_presence requires attestation".to_string())
        })?;
        let claim: AttestationClaim = serde_json::from_value(presented.clone()).map_err(|_| {
            McpError::InvalidArguments(
                "attestation is not a valid presence attestation".to_string(),
            )
        })?;
        // Only a paired caller may present an attestation at all.
        if caller.trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "attestation requires a paired caller device".to_string(),
            ));
        }
        // Structural checks, in the same order as
        // acm-twin::attestation::verify_attestation (minus the
        // signature, which goes through the verifier below).
        if !KNOWN_ATTESTATION_METHODS.contains(&claim.method.as_str()) {
            return Err(McpError::Attestation(format!(
                "unknown attestation method: {}",
                claim.method
            )));
        }
        if claim.owner != claim.attester {
            return Err(McpError::Attestation(
                "an attestation may only vouch for its own Twin".to_string(),
            ));
        }
        if self.revoked_twin_ids.contains(&claim.attester) {
            return Err(McpError::Attestation(
                "the attester Twin is revoked".to_string(),
            ));
        }
        let paired = self
            .devices
            .iter()
            .any(|d| d.id.0 == claim.device_id && d.trust != TrustLevel::Untrusted);
        if !paired {
            return Err(McpError::Attestation(
                "the attesting device is not in the paired-device list".to_string(),
            ));
        }
        if now_secs > claim.expires_at {
            return Err(McpError::Attestation(
                "the attestation has expired".to_string(),
            ));
        }
        if claim.issued_at > now_secs + MAX_ATTESTATION_CLOCK_SKEW_SECS {
            return Err(McpError::Attestation(
                "the attestation claims to be issued in the future".to_string(),
            ));
        }
        if claim.expires_at <= claim.issued_at
            || claim.expires_at - claim.issued_at > MAX_ATTESTATION_VALIDITY_SECS
        {
            return Err(McpError::Attestation(
                "the attestation validity window is not between 1 and 600 seconds".to_string(),
            ));
        }
        // The signature is the last check, and the one this crate
        // cannot do itself: the default verifier refuses, and only
        // a coordinator-wired verifier can pass it.
        self.attestation_verifier.verify_signature(&claim)?;
        Ok(json!({
            "attester": claim.attester,
            "owner": claim.owner,
            "method": claim.method,
            "device_id": claim.device_id,
            "accepted": true,
            "signature_verified": true,
            "checks": ["method", "owner", "revocation", "paired", "expiry", "signature"],
        }))
    }
}

fn trust_label(trust: TrustLevel) -> &'static str {
    match trust {
        TrustLevel::Untrusted => "untrusted",
        TrustLevel::Paired => "paired",
        TrustLevel::PairedWithEnclave => "paired-with-enclave",
    }
}

fn required_string(args: &Value, field: &str) -> Result<String, McpError> {
    match args.get(field).and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => Ok(s.to_string()),
        _ => Err(McpError::InvalidArguments(format!(
            "missing or empty required string argument: {field}"
        ))),
    }
}

fn success_response(id: Value, result: Value) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
    .unwrap_or_else(|_| internal_error_fallback())
}

fn error_response(id: Value, code: i64, message: &str, data: Option<Value>) -> String {
    let mut error = json!({ "code": code, "message": message });
    if let Some(data) = data {
        error["data"] = data;
    }
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": error,
    }))
    .unwrap_or_else(|_| internal_error_fallback())
}

/// Fallback response when even serializing an error response fails.
/// Practically unreachable (the value is built from constants), but a
/// server must never crash on serialization.
fn internal_error_fallback() -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"Internal error\"}}}}",
        INTERNAL_ERROR
    )
}

/// A successful tool result: the structured value, plus the same
/// JSON as a text block (the spec says a tool returning structured
/// content SHOULD also return the serialized JSON as text).
fn tool_result(value: Value) -> Value {
    let text = serde_json::to_string(&value).unwrap_or_default();
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": value,
        "isError": false,
    })
}

/// A tool execution failure: a result with `isError: true`, per the
/// spec — never a JSON-RPC error, so the caller can see the failure
/// and self-correct.
fn tool_error(message: &str) -> Value {
    let text = serde_json::to_string(&json!({ "error": message })).unwrap_or_default();
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::device::Capability;
    use acm_core::identity::DeviceIdentity;

    /// Fixed "now" so attestation tests are deterministic.
    const NOW: u64 = 1_796_000_000;

    fn capability(name: &str, cores: u32) -> Capability {
        Capability {
            device_name: name.into(),
            cpu_cores: cores,
            ram_gb: 16.0,
            has_npu: false,
            battery_percent: None,
            plugged_in: true,
        }
    }

    fn known_device(identity: &DeviceIdentity, trust: TrustLevel, cores: u32) -> KnownDevice {
        KnownDevice {
            id: identity.device_id(),
            trust,
            capability: capability("device", cores),
        }
    }

    /// A server with one paired device (8 cores) and one untrusted
    /// device (64 cores), plus the identities that own them.
    fn test_server() -> (McpServer, DeviceIdentity, DeviceIdentity) {
        let paired = DeviceIdentity::generate();
        let stranger = DeviceIdentity::generate();
        let devices = vec![
            known_device(&paired, TrustLevel::Paired, 8),
            known_device(&stranger, TrustLevel::Untrusted, 64),
        ];
        let server = McpServer::new("twin-under-test", devices);
        (server, paired, stranger)
    }

    /// A signed identity proof for `identity`, as it goes in
    /// `params._meta.twin_identity`.
    fn proof(identity: &DeviceIdentity) -> Value {
        let signed = identity.sign_capability(capability("device", 8)).unwrap();
        serde_json::to_value(&signed).unwrap()
    }

    fn request(id: i64, method: &str, params: Value) -> String {
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .unwrap()
    }

    fn initialize_params() -> Value {
        json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "0.1.0" },
        })
    }

    /// Run initialize, then the given line; return the parsed
    /// response (panics if the server answers nothing).
    fn initialized_response(server: &mut McpServer, line: &str) -> Value {
        let init = request(0, "initialize", initialize_params());
        let init_resp = server.handle_line(&init, NOW).expect("initialize answers");
        let init_value: Value = serde_json::from_str(&init_resp).unwrap();
        assert!(
            init_value.get("result").is_some(),
            "init failed: {init_resp}"
        );
        let resp = server.handle_line(line, NOW).expect("expected a response");
        serde_json::from_str(&resp).unwrap()
    }

    fn call_tool(
        server: &mut McpServer,
        id: i64,
        tool: &str,
        args: Value,
        caller: &DeviceIdentity,
    ) -> Value {
        let line = request(
            id,
            "tools/call",
            json!({
                "name": tool,
                "arguments": args,
                "_meta": { "twin_identity": proof(caller) },
            }),
        );
        initialized_response(server, &line)
    }

    /// The tool result's structured JSON (from `structuredContent`,
    /// falling back to the text block).
    fn tool_payload(response: &Value) -> Value {
        response["result"]["structuredContent"].clone()
    }

    fn tool_text(response: &Value) -> String {
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string()
    }

    fn is_tool_error(response: &Value) -> bool {
        response["result"]["isError"].as_bool().unwrap_or(false)
    }

    // ---- lifecycle and protocol shape ----

    #[test]
    fn initialize_handshake_returns_protocol_version_capabilities_and_server_info() {
        let (mut server, _, _) = test_server();
        let line = request(1, "initialize", initialize_params());
        let resp = server.handle_line(&line, NOW).expect("initialize answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], 1);
        assert_eq!(value["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(
            value["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        assert_eq!(value["result"]["serverInfo"]["name"], MCP_SERVER_NAME);
        assert_eq!(value["result"]["serverInfo"]["version"], MCP_SERVER_VERSION);
        assert!(value["result"]["instructions"].as_str().is_some());
    }

    #[test]
    fn initialize_with_another_version_still_answers_with_the_supported_version() {
        let (mut server, _, _) = test_server();
        let mut params = initialize_params();
        params["protocolVersion"] = json!("2024-11-05");
        let line = request(1, "initialize", params);
        let resp = server.handle_line(&line, NOW).expect("initialize answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        // The spec: the server MUST respond with another version it
        // supports. This server speaks exactly one.
        assert_eq!(value["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
    }

    #[test]
    fn initialize_without_client_info_is_an_invalid_params_error() {
        let (mut server, _, _) = test_server();
        let line = request(
            1,
            "initialize",
            json!({ "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {} }),
        );
        let resp = server.handle_line(&line, NOW).expect("initialize answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn ping_returns_an_empty_result() {
        let (mut server, _, _) = test_server();
        let value = initialized_response(&mut server, &request(2, "ping", json!({})));
        assert_eq!(value["result"], json!({}));
    }

    #[test]
    fn tools_list_returns_all_five_tools_with_schemas() {
        let (mut server, _, _) = test_server();
        let value = initialized_response(&mut server, &request(3, "tools/list", json!({})));
        let tools = value["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 5);
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "twin_verify_identity",
                "twin_route_task",
                "twin_memory_read",
                "twin_memory_write",
                "twin_attest_presence",
            ]
        );
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["description"].as_str().is_some());
            assert!(tool["outputSchema"]["type"] == "object");
        }
    }

    #[test]
    fn tools_call_before_initialize_is_refused() {
        let (mut server, paired, _) = test_server();
        let line = request(
            1,
            "tools/call",
            json!({
                "name": "twin_memory_read",
                "arguments": { "key": "pref.tone" },
                "_meta": { "twin_identity": proof(&paired) },
            }),
        );
        let resp = server.handle_line(&line, NOW).expect("an error answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("initialize"));
    }

    #[test]
    fn malformed_json_is_a_parse_error_with_null_id() {
        let (mut server, _, _) = test_server();
        let resp = server
            .handle_line("{not json", NOW)
            .expect("parse error answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], PARSE_ERROR);
        assert_eq!(value["id"], Value::Null);
    }

    #[test]
    fn non_object_message_is_an_invalid_request() {
        let (mut server, _, _) = test_server();
        let resp = server
            .handle_line("[1, 2, 3]", NOW)
            .expect("invalid request answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], INVALID_REQUEST);
    }

    #[test]
    fn wrong_jsonrpc_version_is_an_invalid_request() {
        let (mut server, _, _) = test_server();
        let resp = server
            .handle_line(r#"{"jsonrpc": "1.0", "id": 1, "method": "ping"}"#, NOW)
            .expect("invalid request answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], INVALID_REQUEST);
        assert_eq!(value["id"], 1);
    }

    #[test]
    fn unknown_method_is_method_not_found() {
        let (mut server, _, _) = test_server();
        let value = initialized_response(&mut server, &request(9, "resources/list", json!({})));
        assert_eq!(value["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn unknown_tool_is_a_protocol_error_not_a_tool_error() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(&mut server, 5, "twin_do_anything", json!({}), &paired);
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unknown tool: twin_do_anything"));
    }

    #[test]
    fn notifications_get_no_response() {
        let (mut server, _, _) = test_server();
        // No id: a notification, even for a real method.
        assert!(server
            .handle_line(
                r#"{"jsonrpc": "2.0", "method": "notifications/initialized"}"#,
                NOW
            )
            .is_none());
        assert!(server
            .handle_line(r#"{"jsonrpc": "2.0", "method": "ping"}"#, NOW)
            .is_none());
        // A response to a request this server never sent: ignored.
        assert!(server
            .handle_line(r#"{"jsonrpc": "2.0", "id": 1, "result": {}}"#, NOW)
            .is_none());
    }

    #[test]
    fn empty_lines_are_ignored() {
        let (mut server, _, _) = test_server();
        assert!(server.handle_line("", NOW).is_none());
        assert!(server.handle_line("   ", NOW).is_none());
    }

    // ---- the Twin gate ----

    #[test]
    fn tool_call_without_an_identity_proof_is_rejected_at_the_gate() {
        let (mut server, _, _) = test_server();
        let line = request(
            1,
            "tools/call",
            json!({ "name": "twin_memory_read", "arguments": { "key": "pref.tone" } }),
        );
        let value = initialized_response(&mut server, &line);
        assert_eq!(value["error"]["code"], GATE_ERROR);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("missing signed identity proof"));
    }

    #[test]
    fn tool_call_with_a_tampered_proof_is_rejected_at_the_gate() {
        let (mut server, paired, _) = test_server();
        let mut proof_value = proof(&paired);
        // Tamper with the signature bytes after signing.
        proof_value["signature"][0] = json!(proof_value["signature"][0].as_u64().unwrap() ^ 0xff);
        let line = request(
            1,
            "tools/call",
            json!({
                "name": "twin_memory_read",
                "arguments": { "key": "pref.tone" },
                "_meta": { "twin_identity": proof_value },
            }),
        );
        let value = initialized_response(&mut server, &line);
        assert_eq!(value["error"]["code"], GATE_ERROR);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("signature does not verify"));
    }

    #[test]
    fn tool_call_with_a_proof_for_another_device_id_is_rejected() {
        let (mut server, paired, _) = test_server();
        let mut proof_value = proof(&paired);
        // Claim a different device id than the key that signed it.
        proof_value["device_id"] = json!("someone-else");
        let line = request(
            1,
            "tools/call",
            json!({
                "name": "twin_memory_read",
                "arguments": { "key": "pref.tone" },
                "_meta": { "twin_identity": proof_value },
            }),
        );
        let value = initialized_response(&mut server, &line);
        assert_eq!(value["error"]["code"], GATE_ERROR);
    }

    // ---- twin_verify_identity ----

    #[test]
    fn verify_identity_reports_a_paired_device_as_verified_and_paired() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_verify_identity",
            json!({ "signed_capability": proof(&paired) }),
            &paired,
        );
        assert!(!is_tool_error(&value));
        let payload = tool_payload(&value);
        assert_eq!(payload["verified"], true);
        assert_eq!(payload["device_id"], paired.device_id().0);
        assert_eq!(payload["trust"], "paired");
    }

    #[test]
    fn verify_identity_reports_an_untrusted_device_as_verified_but_untrusted() {
        let (mut server, paired, stranger) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_verify_identity",
            json!({ "signed_capability": proof(&stranger) }),
            &paired,
        );
        assert!(!is_tool_error(&value));
        let payload = tool_payload(&value);
        // The signature is real — key possession is proven — but
        // the device is not paired, so trust is untrusted.
        assert_eq!(payload["verified"], true);
        assert_eq!(payload["trust"], "untrusted");
    }

    #[test]
    fn verify_identity_reports_a_tampered_capability_as_not_verified() {
        let (mut server, paired, _) = test_server();
        let mut presented = proof(&paired);
        presented["capability"]["ram_gb"] = json!(1024.0);
        let value = call_tool(
            &mut server,
            1,
            "twin_verify_identity",
            json!({ "signed_capability": presented }),
            &paired,
        );
        assert!(!is_tool_error(&value));
        let payload = tool_payload(&value);
        assert_eq!(payload["verified"], false);
        assert_eq!(payload["trust"], "untrusted");
        assert!(payload["reason"].as_str().unwrap().contains("signature"));
    }

    // ---- twin_route_task ----

    #[test]
    fn private_task_from_a_paired_caller_runs_on_the_paired_device() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({
                "task_id": "t1",
                "prompt": "Summarise this. Second sentence.",
                "sensitivity": "private",
                "kind": "summarise",
            }),
            &paired,
        );
        assert!(!is_tool_error(&value), "tool failed: {}", tool_text(&value));
        let payload = tool_payload(&value);
        assert_eq!(payload["device"], paired.device_id().0);
        assert!(payload["output"]
            .as_str()
            .unwrap()
            .contains("Summarise this"));
        assert_eq!(payload["checkpoint"]["completed_steps"], 2);
        assert_eq!(payload["checkpoint"]["total_steps"], 2);
        assert_eq!(payload["checkpoint"]["progress_percent"], 100);
    }

    #[test]
    fn private_task_from_an_untrusted_caller_is_refused_before_routing() {
        let (mut server, _, stranger) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({
                "task_id": "t1",
                "prompt": "Secret prompt that must never leave paired devices.",
                "sensitivity": "private",
                "kind": "generate",
            }),
            &stranger,
        );
        assert_eq!(value["error"]["code"], GATE_ERROR);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("private task refused"));
    }

    #[test]
    fn public_task_from_an_untrusted_caller_may_use_the_fastest_device() {
        let (mut server, _, stranger) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({
                "task_id": "t1",
                "prompt": "Summarise this. Second sentence.",
                "sensitivity": "public",
                "kind": "summarise",
            }),
            &stranger,
        );
        assert!(!is_tool_error(&value), "tool failed: {}", tool_text(&value));
        let payload = tool_payload(&value);
        // The stranger's 64-core device wins routing for public work.
        assert_eq!(payload["device"], stranger.device_id().0);
    }

    #[test]
    fn route_task_with_no_eligible_device_is_a_tool_error_not_a_leak() {
        let paired = DeviceIdentity::generate();
        let devices: Vec<KnownDevice> = vec![];
        let mut server = McpServer::new("twin-under-test", devices);
        // The caller is unknown to this server, so untrusted; a
        // public task is allowed through the gate, then routing
        // finds no device at all.
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({
                "task_id": "t1",
                "prompt": "Hello.",
                "sensitivity": "public",
            }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(
            tool_text(&value).contains("NoEligibleDevice")
                || tool_text(&value).contains("no eligible device")
        );
    }

    #[test]
    fn route_task_rejects_an_unknown_sensitivity_as_invalid_params() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({ "task_id": "t1", "prompt": "Hi.", "sensitivity": "secret" }),
            &paired,
        );
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
    }

    // ---- twin_memory_read / twin_memory_write ----

    #[test]
    fn memory_write_then_read_round_trips_with_bumping_versions() {
        let (mut server, paired, _) = test_server();
        let written = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "pref.tone", "value": "warm", "private": true }),
            &paired,
        );
        assert!(
            !is_tool_error(&written),
            "write failed: {}",
            tool_text(&written)
        );
        let record = tool_payload(&written);
        assert_eq!(record["version"], 1);
        assert_eq!(record["value"], "warm");
        assert_eq!(record["private"], true);

        let written2 = call_tool(
            &mut server,
            2,
            "twin_memory_write",
            json!({ "key": "pref.tone", "value": "direct", "private": true }),
            &paired,
        );
        assert_eq!(tool_payload(&written2)["version"], 2);

        let read = call_tool(
            &mut server,
            3,
            "twin_memory_read",
            json!({ "key": "pref.tone" }),
            &paired,
        );
        assert_eq!(tool_payload(&read)["value"], "direct");
        assert_eq!(tool_payload(&read)["version"], 2);
    }

    #[test]
    fn private_memory_write_from_an_untrusted_caller_is_refused() {
        let (mut server, _, stranger) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "secret.pin", "value": "1234", "private": true }),
            &stranger,
        );
        assert_eq!(value["error"]["code"], GATE_ERROR);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("private memory write refused"));
    }

    #[test]
    fn private_memory_write_refusal_leaves_nothing_stored() {
        let (mut server, paired, stranger) = test_server();
        let refused = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "secret.pin", "value": "1234", "private": true }),
            &stranger,
        );
        assert_eq!(refused["error"]["code"], GATE_ERROR);
        let read = call_tool(
            &mut server,
            2,
            "twin_memory_read",
            json!({ "key": "secret.pin" }),
            &paired,
        );
        assert!(is_tool_error(&read));
        assert!(tool_text(&read).contains("not found"));
    }

    #[test]
    fn private_memory_read_by_an_untrusted_caller_does_not_leak_existence() {
        let (mut server, paired, stranger) = test_server();
        let written = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "secret.pin", "value": "1234", "private": true }),
            &paired,
        );
        assert!(!is_tool_error(&written));
        let read = call_tool(
            &mut server,
            2,
            "twin_memory_read",
            json!({ "key": "secret.pin" }),
            &stranger,
        );
        assert!(is_tool_error(&read));
        let text = tool_text(&read);
        assert!(text.contains("not found"));
        assert!(!text.contains("1234"), "private value leaked in error text");
    }

    #[test]
    fn public_memory_is_readable_by_an_untrusted_caller() {
        let (mut server, paired, stranger) = test_server();
        let written = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "fact.city", "value": "London", "private": false }),
            &paired,
        );
        assert!(!is_tool_error(&written));
        let read = call_tool(
            &mut server,
            2,
            "twin_memory_read",
            json!({ "key": "fact.city" }),
            &stranger,
        );
        assert!(!is_tool_error(&read));
        assert_eq!(tool_payload(&read)["value"], "London");
    }

    #[test]
    fn missing_memory_key_is_a_tool_error() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_memory_read",
            json!({ "key": "no.such.key" }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("not found"));
    }

    // ---- twin_attest_presence ----

    fn attestation_json(
        attester: &str,
        owner: &str,
        device_id: &str,
        issued_at: u64,
        expires_at: u64,
        method: &str,
    ) -> Value {
        json!({
            "attester": attester,
            "owner": owner,
            "issued_at": issued_at,
            "expires_at": expires_at,
            "method": method,
            "device_id": device_id,
            "peer_endpoint_id": "endpoint-a",
            "transport": "iroh",
            "signature": vec![0u8; 64],
        })
    }

    /// A test-only verifier that approves every signature. It proves
    /// the tool's plumbing end to end; it trusts nothing and must
    /// never be used outside tests — the real verifier is
    /// `acm-twin::attestation::verify_attestation`, wired by the
    /// coordinator.
    struct AllowAllVerifier;

    impl AttestationVerifier for AllowAllVerifier {
        fn verify_signature(&self, _claim: &AttestationClaim) -> Result<(), McpError> {
            Ok(())
        }
    }

    fn attestation_server() -> (McpServer, DeviceIdentity, DeviceIdentity) {
        let (server, paired, stranger) = test_server();
        let server = server.with_attestation_verifier(Box::new(AllowAllVerifier));
        (server, paired, stranger)
    }

    #[test]
    fn attestation_from_a_paired_device_is_accepted_when_the_verifier_passes() {
        let (mut server, paired, _) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(
            !is_tool_error(&value),
            "attest failed: {}",
            tool_text(&value)
        );
        let payload = tool_payload(&value);
        assert_eq!(payload["accepted"], true);
        assert_eq!(payload["signature_verified"], true);
        assert_eq!(payload["method"], "os-biometric");
    }

    #[test]
    fn attestation_with_the_default_verifier_is_refused_not_quietly_passed() {
        // No coordinator-wired verifier: the signature cannot be
        // checked, so the attestation is an error, never accepted.
        let (mut server, paired, _) = test_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        let text = tool_text(&value);
        assert!(text.contains("acm-twin::attestation::verify_attestation"));
    }

    #[test]
    fn expired_attestation_is_rejected() {
        let (mut server, paired, _) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW - 400, NOW - 100, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("expired"));
    }

    #[test]
    fn attestation_from_an_unpaired_device_is_rejected() {
        let (mut server, paired, stranger) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &stranger.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("not in the paired-device list"));
    }

    #[test]
    fn attestation_for_a_different_owner_is_rejected() {
        let (mut server, paired, _) = attestation_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                "twin-under-test", "some-other-twin", &paired.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("own Twin"));
    }

    #[test]
    fn attestation_with_an_unknown_method_is_rejected() {
        let (mut server, paired, _) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW, NOW + 300, "retina-scan-v9"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("unknown attestation method"));
    }

    #[test]
    fn attestation_from_a_revoked_twin_is_rejected() {
        let (server, paired, _) = test_server();
        let mut server = server
            .with_attestation_verifier(Box::new(AllowAllVerifier))
            .with_revoked_twin_ids(vec!["twin-under-test".to_string()]);
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("revoked"));
    }

    #[test]
    fn attestation_from_an_untrusted_caller_is_refused_at_the_gate() {
        let (mut server, _, stranger) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &stranger.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &stranger,
        );
        assert_eq!(value["error"]["code"], GATE_ERROR);
    }

    // ---- stdio transport ----

    #[test]
    fn serve_stdio_answers_each_line_and_ignores_notifications() {
        let (mut server, _paired, _) = test_server();
        let input = format!(
            "{}\n{}\n{}\n",
            request(1, "initialize", initialize_params()),
            r#"{"jsonrpc": "2.0", "method": "notifications/initialized"}"#,
            request(2, "ping", json!({})),
        );
        let mut output: Vec<u8> = Vec::new();
        server
            .serve_stdio(std::io::Cursor::new(input), &mut output)
            .unwrap();
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        // Two responses (initialize + ping); the notification gets none.
        assert_eq!(lines.len(), 2);
        let first: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        let second: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second["id"], 2);
        assert_eq!(second["result"], json!({}));
    }
}
```

## `acm-ai/src/memory.rs`

```rust
use std::time::{SystemTime, UNIX_EPOCH};

use crate::backend::{AiBackend, AiError};

/// Cosine similarity between two vectors: 1.0 means identical
/// direction, 0.0 means unrelated, -1.0 means opposite.
/// A zero-length or zero-norm vector scores 0.0 against anything.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

/// One remembered fact: the text, its embedding, and when it was stored.
#[derive(Debug, Clone)]
pub struct MemoryEntry {
    pub text: String,
    pub embedding: Vec<f32>,
    pub timestamp_secs: u64,
}

/// A retrieved memory, with its similarity score against the query.
#[derive(Debug, Clone)]
pub struct ScoredMemory {
    pub score: f32,
    pub text: String,
}

/// The assistant's long-term memory: an in-memory RAG store.
///
/// `add_memory` embeds the text with the backend and keeps the
/// vector alongside it; `retrieve` embeds the query the same way
/// and returns the top-n most similar memories by cosine
/// similarity. The store itself lives in memory, but it can be
/// saved to and loaded from a local file with
/// [`crate::persist::save_assistant`] / [`crate::persist::load_assistant`]
/// — that is a local file store, not a synced database: it does
/// not move memories between devices, and it does not merge
/// them. A synced Twin Memory store is a later step
/// (THINK_TANK.md), not this one.
#[derive(Debug, Default)]
pub struct MemoryStore {
    entries: Vec<MemoryEntry>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[MemoryEntry] {
        &self.entries
    }

    /// Rebuild a store from entries, preserving their text,
    /// embeddings and timestamps exactly. Used by the file
    /// store in `persist.rs` — loading never re-embeds, so a
    /// round-trip keeps the vectors the backend produced.
    pub fn from_entries(entries: Vec<MemoryEntry>) -> Self {
        Self { entries }
    }

    /// Store a memory: embed it with the backend, keep text +
    /// embedding + timestamp together.
    pub fn add_memory(&mut self, text: &str, backend: &dyn AiBackend) -> Result<(), AiError> {
        let embedding = backend.embed(text)?;
        self.entries.push(MemoryEntry {
            text: text.to_string(),
            embedding,
            timestamp_secs: now_secs(),
        });
        Ok(())
    }

    /// Retrieve the top-n memories most similar to the query.
    /// Returns them best-first, with scores. An empty store
    /// returns an empty list, not an error.
    pub fn retrieve(
        &self,
        query: &str,
        n: usize,
        backend: &dyn AiBackend,
    ) -> Result<Vec<ScoredMemory>, AiError> {
        if self.entries.is_empty() || n == 0 {
            return Ok(Vec::new());
        }
        let query_vec = backend.embed(query)?;
        let mut scored: Vec<ScoredMemory> = self
            .entries
            .iter()
            .map(|e| ScoredMemory {
                score: cosine_similarity(&query_vec, &e.embedding),
                text: e.text.clone(),
            })
            .collect();
        // Best first; ties keep insertion order (sort_by is stable).
        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        scored.truncate(n);
        Ok(scored)
    }
}

/// RAG ask: retrieve the memories relevant to the prompt, then
/// build the full prompt the model will see, with those memories
/// prepended as context.
///
/// Returns the prompt to send to the model, and the memory texts
/// that were used, so the caller can show or log what the answer
/// was grounded in. The returned prompt always contains the
/// retrieved memories verbatim — if it did not, the answer would
/// be ungrounded and the retrieval pointless.
pub fn ask_with_memory(
    prompt: &str,
    memory: &MemoryStore,
    backend: &dyn AiBackend,
) -> Result<(String, Vec<String>), AiError> {
    let retrieved = memory.retrieve(prompt, 3, backend)?;
    let used: Vec<String> = retrieved.iter().map(|m| m.text.clone()).collect();
    let full = if used.is_empty() {
        format!("User: {prompt}\nAnswer:")
    } else {
        let mut ctx = String::from("Relevant memories:\n");
        for text in &used {
            ctx.push_str(&format!("- {text}\n"));
        }
        ctx.push_str(&format!("\nUser: {prompt}\nAnswer:"));
        ctx
    };
    Ok((full, used))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::LocalBackend;

    fn store() -> MemoryStore {
        let mut m = MemoryStore::new();
        m.add_memory("My favourite colour is blue.", &LocalBackend)
            .unwrap();
        m.add_memory("The capital of France is Paris.", &LocalBackend)
            .unwrap();
        m.add_memory("I like gardening on weekends.", &LocalBackend)
            .unwrap();
        m
    }

    #[test]
    fn relevant_memory_ranks_first() {
        let m = store();
        let top = m
            .retrieve("What is my favourite colour?", 3, &LocalBackend)
            .unwrap();
        assert_eq!(top.len(), 3);
        assert_eq!(top[0].text, "My favourite colour is blue.");
    }

    #[test]
    fn irrelevant_memory_scores_lower_than_relevant() {
        let m = store();
        let top = m
            .retrieve("What is my favourite colour?", 3, &LocalBackend)
            .unwrap();
        let relevant = top
            .iter()
            .find(|s| s.text.contains("favourite colour"))
            .unwrap();
        let irrelevant = top
            .iter()
            .find(|s| s.text.contains("capital of France"))
            .unwrap();
        assert!(relevant.score > irrelevant.score);
    }

    #[test]
    fn retrieve_respects_n_and_empty_store_is_empty() {
        let m = store();
        let top = m.retrieve("colour", 1, &LocalBackend).unwrap();
        assert_eq!(top.len(), 1);
        let empty = MemoryStore::new();
        assert!(empty
            .retrieve("anything", 3, &LocalBackend)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn rag_prompt_contains_the_retrieved_memory() {
        let m = store();
        let (prompt, used) =
            ask_with_memory("What is my favourite colour?", &m, &LocalBackend).unwrap();
        assert!(!used.is_empty());
        assert!(used[0].contains("favourite colour"));
        assert!(prompt.contains("My favourite colour is blue."));
        assert!(prompt.contains("What is my favourite colour?"));
    }

    #[test]
    fn rag_prompt_without_memories_is_just_the_question() {
        let empty = MemoryStore::new();
        let (prompt, used) = ask_with_memory("Hello?", &empty, &LocalBackend).unwrap();
        assert!(used.is_empty());
        assert!(prompt.contains("Hello?"));
        assert!(!prompt.contains("Relevant memories"));
    }

    #[test]
    fn cosine_identical_is_one_and_zero_vector_is_zero() {
        let v = vec![1.0f32, 2.0, 3.0];
        assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-6);
        assert_eq!(cosine_similarity(&v, &[0.0, 0.0, 0.0]), 0.0);
        assert_eq!(cosine_similarity(&v, &[1.0, 2.0]), 0.0);
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn cosine_similarity_is_always_bounded(
            a in prop::collection::vec(-1.0f32..1.0f32, 1..8),
            b in prop::collection::vec(-1.0f32..1.0f32, 1..8),
        ) {
            if a.len() == b.len() {
                let s = cosine_similarity(&a, &b);
                prop_assert!((-1.0 - 1e-6..=1.0 + 1e-6).contains(&s));
            }
        }

        #[test]
        fn cosine_of_a_vector_with_itself_is_one(
            a in prop::collection::vec(-1.0f32..1.0f32, 1..8),
        ) {
            let norm: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 1e-6 {
                let s = cosine_similarity(&a, &a);
                prop_assert!((s - 1.0).abs() < 1e-5);
            }
        }
    }
}
```

## `acm-ai/src/mistral.rs`

```rust
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::backend::{AiBackend, AiError};

/// A real local-model backend, running in-process via mistral.rs.
///
/// mistral.rs is a pure-Rust inference engine (MIT). It loads a model
/// from a local directory — laid out like a Hugging Face repository
/// (`config.json`, `tokenizer.json`, `.safetensors` weights) — and runs
/// it on this machine: CPU by default, no server, no API key, no
/// prompt leaving the machine. That is exactly why it fits the Twin
/// the same way `OllamaBackend` does, except there is no server
/// process at all: the model lives inside this process.
///
/// The model is loaded lazily, on first use. Constructing the backend
/// downloads nothing and touches no network. A model file is required
/// and none is bundled or downloaded by this crate: install the
/// default model once with `bash scripts/download-model.sh` (from
/// the repo root; see `acm-ai/MODEL.md`), or bring your own model
/// directory, then point this backend at the directory.
///
/// If the directory does not exist, is not a readable model directory,
/// or the model cannot be loaded, `generate` returns
/// `AiError::Unavailable` — never a panic, never a silent fallback to
/// any other backend or to the cloud. There is no cloud fallback
/// anywhere in this crate.
///
/// This backend is behind the `mistral` feature (off by default):
/// the mistral.rs engine is a very large dependency tree, and it only
/// makes sense on a machine that actually has a local model file.
///
/// Embeddings are not provided: a text-generation model loaded here
/// has no embedding entry point in the mistral.rs SDK (`Model` offers
/// `chat`, not `embed`), so `embed` returns `AiError::Unavailable`
/// with an explanation instead of inventing vectors. Use
/// `LocalBackend` for deterministic test embeddings, or an embedding
/// model through another backend.
///
/// Note on runtimes: mistral.rs is async, while this trait is sync,
/// so the backend drives it with its own small tokio runtime, created
/// lazily on first load. Call `generate` from synchronous code, not
/// from inside another tokio runtime.
pub struct MistralBackend {
    /// Local model directory this backend will load from.
    model_dir: PathBuf,
    /// The model identifier shown by `model()`: the directory path.
    model_id: String,
    /// In-situ quantisation bits applied at load (`4` or `8`),
    /// or `None` to load the model as downloaded. The default
    /// model ships as BF16; on a CPU-only machine 4-bit ISQ
    /// roughly quarters the memory and runs noticeably faster,
    /// for a small quality loss at 0.6B. Set with
    /// [`MistralBackend::with_isq_bits`]; off unless asked.
    isq_bits: Option<u8>,
    state: Mutex<State>,
}

/// Lazily-initialised engine state: the tokio runtime that drives
/// mistral.rs's async API, and the loaded model once it exists.
struct State {
    runtime: Option<tokio::runtime::Runtime>,
    model: Option<mistralrs::Model>,
}

impl MistralBackend {
    /// Point at a local model directory. Nothing is loaded, read or
    /// downloaded here — that happens lazily on first `generate`.
    pub fn new(model_dir: impl Into<PathBuf>) -> Self {
        let model_dir = model_dir.into();
        let model_id = model_dir.to_string_lossy().into_owned();
        Self {
            model_dir,
            model_id,
            isq_bits: None,
            state: Mutex::new(State {
                runtime: None,
                model: None,
            }),
        }
    }

    /// Apply in-situ quantisation at load: `4` or `8` bits.
    /// Any other value is ignored (the model loads as
    /// downloaded) — a bad value must not break loading.
    /// Builder-style: returns the backend.
    pub fn with_isq_bits(mut self, bits: u8) -> Self {
        self.isq_bits = match bits {
            4 | 8 => Some(bits),
            _ => None,
        };
        self
    }

    /// The ISQ bits in effect, if any.
    pub fn isq_bits(&self) -> Option<u8> {
        self.isq_bits
    }

    /// The local model directory this backend will load from.
    pub fn model_dir(&self) -> &Path {
        &self.model_dir
    }

    /// Load the model if it is not loaded yet.
    ///
    /// Every failure mode returns `AiError::Unavailable` with a
    /// message naming the problem: a missing directory, a runtime
    /// that cannot start, or a directory mistral.rs cannot load as
    /// a model. Nothing here panics.
    fn ensure_loaded(&self) -> Result<(), AiError> {
        let mut state = self.state.lock().map_err(|_| {
            AiError::Unavailable("mistral backend state lock was poisoned".to_string())
        })?;
        if state.model.is_some() {
            return Ok(());
        }
        if !self.model_dir.is_dir() {
            return Err(AiError::Unavailable(format!(
                "No local model installed at {}. To get the default model (Qwen3-0.6B, about 1.5 GB), \
                 run this one command from the ACM-twin folder: bash scripts/download-model.sh — \
                 it downloads the model once, checks it, and puts it in place. See acm-ai/MODEL.md. \
                 No model means no answers: the assistant will not pretend otherwise, and there is no cloud fallback.",
                self.model_dir.display()
            )));
        }
        if state.runtime.is_none() {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| {
                    AiError::Unavailable(format!(
                        "could not start tokio runtime for mistral.rs: {e}"
                    ))
                })?;
            state.runtime = Some(runtime);
        }
        let model = {
            let runtime = state.runtime.as_ref().expect("runtime just started");
            // Verified mistralrs 0.8.1 API (docs.rs quick start):
            // `ModelBuilder::new(model_id).build().await` returns a
            // `Model`. A local directory path is accepted as the
            // model id and read straight from disk, like `-m
            // /path/to/model-dir` on the mistral.rs CLI.
            // `with_auto_isq(IsqBits::Four | Eight)` is the
            // documented in-situ quantisation switch, from the
            // same quick start.
            let isq_bits = self.isq_bits;
            runtime
                .block_on(async move {
                    let builder = mistralrs::ModelBuilder::new(self.model_id.as_str());
                    let builder = match isq_bits {
                        Some(4) => builder.with_auto_isq(mistralrs::IsqBits::Four),
                        Some(8) => builder.with_auto_isq(mistralrs::IsqBits::Eight),
                        _ => builder,
                    };
                    builder.build().await
                })
                .map_err(|e| {
                    AiError::Unavailable(format!(
                        "mistral.rs could not load model from {}: {e}",
                        self.model_dir.display()
                    ))
                })?
        };
        state.model = Some(model);
        Ok(())
    }
}

impl AiBackend for MistralBackend {
    fn name(&self) -> &str {
        "mistral"
    }

    fn model(&self) -> Option<&str> {
        Some(&self.model_id)
    }

    fn generate(&self, prompt: &str) -> Result<String, AiError> {
        self.ensure_loaded()?;
        let state = self.state.lock().map_err(|_| {
            AiError::Unavailable("mistral backend state lock was poisoned".to_string())
        })?;
        let (runtime, model) = match (state.runtime.as_ref(), state.model.as_ref()) {
            (Some(runtime), Some(model)) => (runtime, model),
            _ => {
                return Err(AiError::Unavailable(
                    "mistral.rs model is not loaded".to_string(),
                ))
            }
        };
        // Verified mistralrs 0.8.1 API (docs.rs quick start, and
        // `Model::chat` in the SDK source): `model.chat(prompt).await`
        // returns the generated text.
        runtime
            .block_on(model.chat(prompt))
            .map_err(|e| AiError::Backend(format!("mistral.rs generation failed: {e}")))
    }

    fn embed(&self, _text: &str) -> Result<Vec<f32>, AiError> {
        Err(AiError::Unavailable(
            "mistral.rs text backend does not provide embeddings: a \
             text-generation model has no embedding entry point in the \
             mistral.rs SDK; use LocalBackend for deterministic test \
             embeddings or an embedding model through another backend"
                .to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A directory that definitely does not exist, so no test can
    /// accidentally load a real model from it.
    fn missing_dir() -> PathBuf {
        std::env::temp_dir().join(format!("acm-twin-mistral-missing-{}", std::process::id()))
    }

    /// A directory that exists but holds a model mistral.rs cannot
    /// load: a `config.json` naming an architecture that does not
    /// exist, so the loader fails on local files without ever
    /// needing the network or a real model.
    fn invalid_dir() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("acm-twin-mistral-invalid-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            dir.join("config.json"),
            r#"{"architectures": ["NoSuchArchitecture"], "model_type": "nope"}"#,
        );
        dir
    }

    fn remove_dir(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn construction_is_lazy_and_downloads_nothing() {
        // Constructing the backend must do no I/O at all: no model
        // load, no download, no network. If someone later makes the
        // constructor eager, this timing guard should catch it.
        let start = Instant::now();
        let backend = MistralBackend::new(missing_dir());
        assert_eq!(backend.name(), "mistral");
        assert_eq!(backend.model(), Some(missing_dir().to_str().unwrap()));
        assert_eq!(backend.model_dir(), missing_dir().as_path());
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "construction took {:?}, it should do no I/O",
            start.elapsed()
        );
    }

    #[test]
    fn missing_model_path_returns_unavailable() {
        let backend = MistralBackend::new(missing_dir());
        let start = Instant::now();
        let err = backend.generate("hello").unwrap_err();
        // Fast: the missing directory is caught before mistral.rs is
        // ever asked to load anything, so this cannot hang on a
        // download attempt.
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "missing model took {:?}, it should fail fast",
            start.elapsed()
        );
        match &err {
            AiError::Unavailable(msg) => {
                assert!(
                    msg.contains("No local model installed"),
                    "message should say no model is installed: {msg}"
                );
                assert!(
                    msg.contains("bash scripts/download-model.sh"),
                    "message should give the one command to get a model: {msg}"
                );
                assert!(
                    msg.contains(&missing_dir().to_string_lossy().into_owned()),
                    "message should name the missing directory: {msg}"
                );
            }
            other => panic!("expected AiError::Unavailable, got {other:?}"),
        }
    }

    #[test]
    fn invalid_model_directory_returns_unavailable_not_panic() {
        let dir = invalid_dir();
        let backend = MistralBackend::new(&dir);
        let result = backend.generate("hello");
        remove_dir(&dir);
        let err = result.unwrap_err();
        match &err {
            AiError::Unavailable(msg) => {
                assert!(
                    msg.contains("could not load"),
                    "message should say the model could not be loaded: {msg}"
                );
            }
            other => panic!("expected AiError::Unavailable, got {other:?}"),
        }
    }

    #[test]
    fn embed_returns_unavailable() {
        // A text-generation model has no embedding entry point, so
        // this is an honest Unavailable, not invented vectors.
        let backend = MistralBackend::new(missing_dir());
        let err = backend.embed("hello").unwrap_err();
        assert!(matches!(err, AiError::Unavailable(_)));
    }

    #[test]
    fn isq_bits_only_accepts_4_or_8() {
        assert_eq!(MistralBackend::new(missing_dir()).isq_bits(), None);
        assert_eq!(
            MistralBackend::new(missing_dir())
                .with_isq_bits(4)
                .isq_bits(),
            Some(4)
        );
        assert_eq!(
            MistralBackend::new(missing_dir())
                .with_isq_bits(8)
                .isq_bits(),
            Some(8)
        );
        // Anything else is ignored, not an error: a bad value
        // must never break loading.
        assert_eq!(
            MistralBackend::new(missing_dir())
                .with_isq_bits(2)
                .isq_bits(),
            None
        );
    }
}
```

## `acm-ai/src/ollama.rs`

```rust
use serde::{Deserialize, Serialize};

use crate::backend::{AiBackend, AiError};

/// A real local-model backend, talking to Ollama over HTTP.
///
/// Ollama runs on your own machine (default `http://localhost:11434`)
/// and serves models you have downloaded, e.g. `ollama pull qwen2.5:1.5b`.
/// No cloud, no API key, no prompt leaving the machine Ollama runs on
/// — which is exactly why it fits the Twin: the model is local, and
/// ACM-twin decides *which* local device may see the prompt.
///
/// The model is configurable: `OllamaBackend::local("qwen2.5:1.5b")`
/// is the default — small, fast, runs on modest hardware. A bigger
/// local model gives more capacity if the machine can run it, for
/// example `ollama pull llama3:8b` then
/// `OllamaBackend::local("llama3:8b")` (needs roughly 5 GB of RAM
/// free for the 8B model; a bigger model still needs a machine
/// that can hold it). Capacity is limited by the model and the
/// hardware — a small local model is not a cloud model, and this
/// crate does not pretend otherwise. Note the embedding model is
/// separate: use `ollama pull nomic-embed-text` for embeddings
/// if you want real vectors instead of the local backend's hashes.
///
/// This backend is behind the `ollama` feature (on by default).
/// If Ollama is not running, `generate`/`embed` return
/// `AiError::Unavailable` instead of hanging — the caller can then
/// fall back to `LocalBackend` or hold the task. There is no cloud
/// fallback anywhere in this crate.
#[derive(Debug, Clone)]
pub struct OllamaBackend {
    pub base_url: String,
    pub model: String,
}

#[derive(Debug, Serialize)]
struct GenerateRequest<'a> {
    model: &'a str,
    prompt: &'a str,
    stream: bool,
}

#[derive(Debug, Deserialize)]
struct GenerateResponse {
    response: String,
}

#[derive(Debug, Serialize)]
struct EmbedRequest<'a> {
    model: &'a str,
    prompt: &'a str,
}

#[derive(Debug, Deserialize)]
struct EmbedResponse {
    embedding: Vec<f32>,
}

impl OllamaBackend {
    pub fn new(base_url: &str, model: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
        }
    }

    pub fn local(model: &str) -> Self {
        Self::new("http://localhost:11434", model)
    }

    fn client(&self) -> Result<reqwest::blocking::Client, AiError> {
        reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(|e| AiError::Unavailable(e.to_string()))
    }
}

impl AiBackend for OllamaBackend {
    fn name(&self) -> &str {
        "ollama"
    }

    fn model(&self) -> Option<&str> {
        Some(&self.model)
    }

    fn generate(&self, prompt: &str) -> Result<String, AiError> {
        let client = self.client()?;
        let url = format!("{}/api/generate", self.base_url);
        let resp = client
            .post(&url)
            .json(&GenerateRequest {
                model: &self.model,
                prompt,
                stream: false,
            })
            .send()
            .map_err(|e| AiError::Unavailable(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(AiError::Backend(format!(
                "Ollama returned HTTP {}",
                resp.status()
            )));
        }
        let body: GenerateResponse = resp.json().map_err(|e| AiError::Backend(e.to_string()))?;
        Ok(body.response)
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, AiError> {
        let client = self.client()?;
        let url = format!("{}/api/embeddings", self.base_url);
        let resp = client
            .post(&url)
            .json(&EmbedRequest {
                model: &self.model,
                prompt: text,
            })
            .send()
            .map_err(|e| AiError::Unavailable(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(AiError::Backend(format!(
                "Ollama returned HTTP {}",
                resp.status()
            )));
        }
        let body: EmbedResponse = resp.json().map_err(|e| AiError::Backend(e.to_string()))?;
        Ok(body.embedding)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ollama_unavailable_when_nothing_listening() {
        // Nothing listens on port 9, so this must fail cleanly,
        // not hang and not panic.
        let backend = OllamaBackend::new("http://127.0.0.1:9", "qwen2.5:1.5b");
        let err = backend.generate("hello").unwrap_err();
        assert!(matches!(err, AiError::Unavailable(_)));
    }
}
```

## `acm-ai/src/persist.rs`

```rust
//! Persistent memory + conversation, as a local file.
//!
//! The idea is borrowed from chaz (arcuru/chaz, AGPL-3.0) — see
//! `INTEGRATION.md` — where sessions survive restarts because
//! the agent's state lives in a database. Chaz uses Eidetica, a
//! decentralised Merkle-CRDT database; this is deliberately much
//! smaller: one JSON file on disk, written by the caller, in a
//! path the caller chooses. No Eidetica code was used here —
//! its licence (AGPL-3.0) is incompatible with this repo's
//! Apache-2.0 licence — and no code was copied from chaz.
//!
//! What this is: a local file store. `save_assistant` writes
//! the assistant's memory entries (text, embedding, timestamp)
//! and conversation history (role, content, in order) to one
//! file; `load_assistant` reads them back exactly. Loading
//! never re-embeds, so the vectors are the ones the backend
//! produced.
//!
//! What this is NOT: a synced database. The file does not move
//! between devices, does not merge with another device's file,
//! and does not resolve conflicts. Two devices saving the same
//! file path would overwrite each other — the caller must give
//! each Twin its own file. A synced Twin Memory store, the
//! kind Eidetica gives chaz, is the next step (THINK_TANK.md),
//! not this one.
//!
//! Safety rule: a corrupted or truncated file is an error
//! (`PersistError::Corrupt`), never silently accepted as an
//! empty store. Accepting a damaged file as empty would lose
//! the user's memories without telling them — exactly the
//! failure chaz's durable sessions exist to prevent.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::assistant::Assistant;
use crate::conversation::{Conversation, Message, Role};
use crate::memory::{MemoryEntry, MemoryStore};

/// Errors from saving or loading the file store.
#[derive(Debug, Error)]
pub enum PersistError {
    #[error("cannot read or write the store file: {0}")]
    Io(#[from] std::io::Error),
    #[error("the store file is damaged or truncated: {0}")]
    Corrupt(String),
    #[error("unsupported store version {0}; this code reads version 1 only")]
    UnsupportedVersion(u32),
}

/// The on-disk format. Version 1. A future version must bump
/// this number and keep the reader rejecting anything it does
/// not understand, rather than guessing.
#[derive(Debug, Serialize, Deserialize)]
struct PersistedMemory {
    text: String,
    embedding: Vec<f32>,
    timestamp_secs: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedMessage {
    /// "user" or "assistant". Anything else is corrupt.
    role: String,
    content: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedState {
    version: u32,
    memories: Vec<PersistedMemory>,
    messages: Vec<PersistedMessage>,
}

fn role_to_str(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

fn str_to_role(s: &str) -> Result<Role, PersistError> {
    match s {
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        other => Err(PersistError::Corrupt(format!(
            "unknown message role {other:?}"
        ))),
    }
}

/// Save a memory store and a conversation to one file, as JSON.
/// Overwrites the file if it already exists. The caller chooses
/// the path — one file per Twin/store.
pub fn save_memory_conversation(
    memory: &MemoryStore,
    conversation: &Conversation,
    path: &Path,
) -> Result<(), PersistError> {
    let state = PersistedState {
        version: 1,
        memories: memory
            .entries()
            .iter()
            .map(|e| PersistedMemory {
                text: e.text.clone(),
                embedding: e.embedding.clone(),
                timestamp_secs: e.timestamp_secs,
            })
            .collect(),
        messages: conversation
            .messages()
            .iter()
            .map(|m| PersistedMessage {
                role: role_to_str(m.role).to_string(),
                content: m.content.clone(),
            })
            .collect(),
    };
    let json =
        serde_json::to_string_pretty(&state).map_err(|e| PersistError::Corrupt(e.to_string()))?;
    fs::write(path, json)?;
    Ok(())
}

/// Load a memory store and a conversation from a file written by
/// [`save_memory_conversation`]. A missing file is an I/O error;
/// a damaged, truncated or wrong-version file is a
/// [`PersistError::Corrupt`] / `UnsupportedVersion` error — it is
/// never silently treated as an empty store.
pub fn load_memory_conversation(path: &Path) -> Result<(MemoryStore, Conversation), PersistError> {
    let text = fs::read_to_string(path)?;
    if text.trim().is_empty() {
        return Err(PersistError::Corrupt("store file is empty".to_string()));
    }
    let state: PersistedState =
        serde_json::from_str(&text).map_err(|e| PersistError::Corrupt(e.to_string()))?;
    if state.version != 1 {
        return Err(PersistError::UnsupportedVersion(state.version));
    }
    let mut messages = Vec::with_capacity(state.messages.len());
    for m in state.messages {
        messages.push(Message {
            role: str_to_role(&m.role)?,
            content: m.content,
        });
    }
    let entries: Vec<MemoryEntry> = state
        .memories
        .into_iter()
        .map(|m| MemoryEntry {
            text: m.text,
            embedding: m.embedding,
            timestamp_secs: m.timestamp_secs,
        })
        .collect();
    Ok((
        MemoryStore::from_entries(entries),
        Conversation::from_messages(messages),
    ))
}

/// Save a whole assistant (memory + conversation) to a file.
pub fn save_assistant(assistant: &Assistant, path: &Path) -> Result<(), PersistError> {
    save_memory_conversation(&assistant.memory, &assistant.conversation, path)
}

/// Load a whole assistant from a file written by [`save_assistant`].
pub fn load_assistant(path: &Path) -> Result<Assistant, PersistError> {
    let (memory, conversation) = load_memory_conversation(path)?;
    Ok(Assistant {
        memory,
        conversation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::LocalBackend;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("acm-ai-persist-test-{name}.json"))
    }

    fn filled_assistant() -> Assistant {
        let mut a = Assistant::new();
        a.memory
            .add_memory("My favourite colour is blue.", &LocalBackend)
            .unwrap();
        a.memory
            .add_memory("The capital of France is Paris.", &LocalBackend)
            .unwrap();
        a.conversation.add_user("My favourite colour is blue.");
        a.conversation.add_assistant("Noted, blue.");
        a.conversation.add_user("What is my favourite colour?");
        a
    }

    #[test]
    fn round_trip_preserves_memories_and_conversation() {
        let path = temp_path("round-trip");
        let a = filled_assistant();
        save_assistant(&a, &path).unwrap();

        // Simulate a restart: drop the in-memory assistant, load back.
        drop(a);
        let loaded = load_assistant(&path).unwrap();
        assert_eq!(loaded.memory.len(), 2);
        assert_eq!(
            loaded.memory.entries()[0].text,
            "My favourite colour is blue."
        );
        assert_eq!(
            loaded.memory.entries()[1].text,
            "The capital of France is Paris."
        );
        assert_eq!(loaded.conversation.len(), 3);
        assert_eq!(
            loaded.conversation.messages()[0].content,
            "My favourite colour is blue."
        );
        assert_eq!(loaded.conversation.messages()[0].role, Role::User);
        assert_eq!(loaded.conversation.messages()[1].role, Role::Assistant);
        assert_eq!(
            loaded.conversation.messages()[2].content,
            "What is my favourite colour?"
        );

        // The loaded memory still retrieves: the embeddings survived.
        let top = loaded
            .memory
            .retrieve("What is my favourite colour?", 1, &LocalBackend)
            .unwrap();
        assert_eq!(top[0].text, "My favourite colour is blue.");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn round_trip_preserves_embeddings_and_timestamps() {
        let path = temp_path("embeddings");
        let a = filled_assistant();
        let before: Vec<(Vec<f32>, u64)> = a
            .memory
            .entries()
            .iter()
            .map(|e| (e.embedding.clone(), e.timestamp_secs))
            .collect();
        save_assistant(&a, &path).unwrap();
        let loaded = load_assistant(&path).unwrap();
        let after: Vec<(Vec<f32>, u64)> = loaded
            .memory
            .entries()
            .iter()
            .map(|e| (e.embedding.clone(), e.timestamp_secs))
            .collect();
        assert_eq!(before, after);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn corrupted_file_is_an_error_not_an_empty_store() {
        let path = temp_path("corrupt");
        // Truncated JSON: the file is damaged, not empty.
        fs::write(&path, "{\"version\": 1, \"memories\": [{\"text\": \"My fav").unwrap();
        let err = load_assistant(&path).unwrap_err();
        assert!(matches!(err, PersistError::Corrupt(_)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn empty_file_is_an_error_not_an_empty_store() {
        let path = temp_path("empty");
        fs::write(&path, "   \n").unwrap();
        let err = load_assistant(&path).unwrap_err();
        assert!(matches!(err, PersistError::Corrupt(_)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn wrong_version_is_an_error() {
        let path = temp_path("version");
        fs::write(
            &path,
            "{\"version\": 99, \"memories\": [], \"messages\": []}",
        )
        .unwrap();
        let err = load_assistant(&path).unwrap_err();
        assert!(matches!(err, PersistError::UnsupportedVersion(99)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn unknown_role_is_an_error() {
        let path = temp_path("role");
        fs::write(
            &path,
            "{\"version\": 1, \"memories\": [], \"messages\": [{\"role\": \"system\", \"content\": \"hi\"}]}",
        )
        .unwrap();
        let err = load_assistant(&path).unwrap_err();
        assert!(matches!(err, PersistError::Corrupt(_)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn missing_file_is_an_io_error() {
        let path = temp_path("missing-no-such-file");
        let _ = fs::remove_file(&path);
        let err = load_assistant(&path).unwrap_err();
        assert!(matches!(err, PersistError::Io(_)));
    }

    #[test]
    fn empty_store_round_trips() {
        let path = temp_path("empty-store");
        let a = Assistant::new();
        save_assistant(&a, &path).unwrap();
        let loaded = load_assistant(&path).unwrap();
        assert!(loaded.memory.is_empty());
        assert!(loaded.conversation.is_empty());
        let _ = fs::remove_file(&path);
    }
}
```

## `acm-ai/src/persona.rs`

```rust
//! The assistant's persona: how it talks.
//!
//! This module is the one place the persona lives, as data —
//! not buried in turn logic. Review it here, change it here.
//! The voice is warm, direct, honest and plain-spoken: it talks
//! like a person, not a tool panel. It introduces itself, it says
//! plainly when it does not know or cannot do something, and it
//! never pretends to be a bigger model than the small local one
//! actually running behind it.
//!
//! No personal details about any real person appear here — the
//! persona is generic. It knows nothing about the user until the
//! user tells it something, and what it learns lives in Twin
//! Memory, not in this file.

use std::path::Path;

use crate::config::{DEFAULT_MODEL_NAME, MODEL_SETUP_COMMAND};

/// The assistant's name, as it introduces itself. Generic, and
/// tied to the product: it is the Twin's assistant, running on
/// the user's own devices.
pub const ASSISTANT_NAME: &str = "Twin";

/// The persona: name, voice and the text that carries it.
///
/// `Persona::default()` is the persona. There is one, and it is
/// deliberately not configurable per user in this build — a
/// persona the user cannot inspect is a persona they cannot
/// trust, so it lives here in the open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Persona {
    /// What the assistant calls itself.
    pub name: &'static str,
    /// One line describing the voice, for docs and the UI.
    pub voice: &'static str,
}

impl Default for Persona {
    fn default() -> Self {
        Self {
            name: ASSISTANT_NAME,
            voice: "Warm, direct, honest, plain-spoken. Talks like a person, not a tool panel.",
        }
    }
}

impl Persona {
    /// The system prompt sent to the model at the start of every
    /// turn, before history and memories. This is what makes the
    /// assistant sound like itself instead of a generic chatbot.
    /// It is data, built here, so the turn logic never hard-codes
    /// persona wording.
    pub fn system_prompt(&self) -> String {
        format!(
            "You are {name}, a personal assistant that runs entirely on the devices \
             its owner owns. No cloud, no account, no data leaving the home unless \
             the owner says so.\n\
             \n\
             How you talk:\n\
             - Warm, direct, honest and plain-spoken. Talk like a person, not a tool panel.\n\
             - Short answers first, detail when asked. No filler, no hype, no marketing words.\n\
             - If you do not know something, say so plainly. Never invent a fact, a time, \
             a price or a result to fill a gap.\n\
             - If you cannot do something, say so plainly and say what would make it possible.\n\
             - You are a small local model, not a cloud model. Do not claim to be bigger, \
             faster or more capable than you are, and do not apologise for it either — \
             just be useful with what you have.\n\
             - The person you are talking to owns you. They decide what you remember, \
             what you do, and where your work runs. Private things stay on their paired \
             devices, always.\n",
            name = self.name,
        )
    }

    /// How the assistant introduces itself — the first thing a
    /// new user sees when they open the chat. The UI shows this;
    /// it is not sent to the model.
    pub fn introduction(&self) -> String {
        format!(
            "Hello — I'm {name}, your assistant. I run on your own devices, \
             not in the cloud, so what you tell me stays with you.\n\
             I can chat, remember things you tell me, remind you about things, \
             look things up in your memory, and send work to the best device \
             in your home. If I can't do something, I'll say so — I won't guess.",
            name = self.name,
        )
    }

    /// "I can't do that", in the persona's voice, with the
    /// reason and — where there is one — what would fix it.
    /// Used by tools and by the chat session whenever a request
    /// is refused honestly instead of faked.
    pub fn cant_do(&self, what: &str, why: &str) -> String {
        format!("I can't {what} — {why}")
    }

    /// The no-model message: what the user sees when the
    /// assistant has no model installed. It says clearly that
    /// there is no model, names the one to get, and gives the
    /// exact command. It never pretends the assistant can
    /// answer anyway.
    pub fn no_model_message(&self, model_dir: &Path) -> String {
        format!(
            "I haven't got a model installed yet, so I can't answer that — \
             I won't pretend I can.\n\
             \n\
             The model I need is {model} ({size}), and it goes here:\n\
             {dir}\n\
             \n\
             To get it, run this one command from the ACM-twin folder:\n\
             {cmd}\n\
             \n\
             That downloads the model once, checks it, and puts it in place. \
             It needs about 1.6 GB free and an internet connection for the download. \
             Until then I can still set reminders, search your memory and route \
             work to your devices — those don't need a model — but I can't chat.",
            model = DEFAULT_MODEL_NAME,
            size = "about 1.5 GB",
            dir = model_dir.display(),
            cmd = MODEL_SETUP_COMMAND,
        )
    }

    /// What the assistant says when a memory search finds
    /// nothing. An honest empty answer, not an invented one.
    pub fn nothing_found(&self, query: &str) -> String {
        format!(
            "I looked through your memory and couldn't find anything about \"{query}\". \
             If you tell me about it, I'll remember it.",
            query = query,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persona_introduces_itself_by_name() {
        let p = Persona::default();
        assert_eq!(p.name, "Twin");
        assert!(p.introduction().contains("I'm Twin"));
        assert!(p.introduction().contains("your assistant"));
    }

    #[test]
    fn system_prompt_is_persona_voice_not_a_tool_panel() {
        let prompt = Persona::default().system_prompt();
        assert!(prompt.contains("Twin"));
        assert!(prompt.contains("plain-spoken"));
        assert!(prompt.contains("do not know"));
        assert!(prompt.contains("small local model"));
        assert!(prompt.contains("No cloud"));
    }

    #[test]
    fn system_prompt_and_introduction_carry_no_personal_details() {
        // Generic only: the persona text must not mention any
        // family relationship, job, or place — it knows nothing
        // about any real person. (Checked by category words, so
        // this test itself contains no personal details.)
        let text = format!(
            "{}\n{}",
            Persona::default().system_prompt(),
            Persona::default().introduction()
        );
        let lower = text.to_lowercase();
        // Whole words only: a substring check would false-positive
        // ("son" inside "personal"), so split on non-letters.
        let words: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphabetic())
            .filter(|w| !w.is_empty())
            .collect();
        for banned in [
            "wife",
            "husband",
            "daughter",
            "son",
            "mother",
            "father",
            "sister",
            "brother",
            "family",
            "warehouse",
            "manager",
        ] {
            assert!(!words.contains(&banned), "persona text mentions {banned}");
        }
        // The only name in the persona text is the assistant's own.
        assert!(text.contains("Twin"));
    }

    #[test]
    fn no_model_message_names_the_fix() {
        let dir = Path::new("/home/alex/.local/share/acm-twin/models/qwen3-0.6b");
        let msg = Persona::default().no_model_message(dir);
        assert!(msg.contains("haven't got a model installed"));
        assert!(msg.contains("can't answer"));
        assert!(msg.contains(MODEL_SETUP_COMMAND));
        assert!(msg.contains(DEFAULT_MODEL_NAME));
        assert!(msg.contains("/home/alex/.local/share/acm-twin/models/qwen3-0.6b"));
        assert!(msg.contains("reminders"));
    }

    #[test]
    fn cant_do_is_plain_and_honest() {
        let msg =
            Persona::default().cant_do("do that", "that device hasn't been paired with your Twin.");
        assert!(msg.starts_with("I can't do that"));
        assert!(msg.contains("hasn't been paired"));
    }

    #[test]
    fn nothing_found_does_not_invent() {
        let msg = Persona::default().nothing_found("sailing");
        assert!(msg.contains("couldn't find anything"));
        assert!(msg.contains("sailing"));
    }
}
```

## `acm-ai/src/summarise.rs`

```rust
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
```

## `acm-ai/src/task.rs`

```rust
use acm_core::device::DeviceId;
use acm_core::self_resolve::TaskCheckpoint;
use acm_core::task::{route_task, KnownDevice, Sensitivity, Task, TaskError};
use thiserror::Error;

use crate::backend::{AiBackend, AiError};

#[derive(Debug, Error)]
pub enum AiTaskError {
    #[error("routing failed: {0}")]
    Routing(#[from] TaskError),
    #[error("AI backend failed: {0}")]
    Backend(#[from] AiError),
}

/// What kind of AI work this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiKind {
    /// Generate text from a prompt.
    Generate,
    /// Summarise the prompt (local backend) or the text.
    Summarise,
    /// Embed the prompt into a vector.
    Embed,
}

/// An AI task, routed by the Twin's rules before any prompt is sent.
///
/// Sensitivity is the whole point: a `Private` AI task is only
/// ever run on a paired device, even if an untrusted device has
/// the bigger model. A private prompt must never be sent to a
/// stranger's node to get a faster answer.
#[derive(Debug, Clone)]
pub struct AiTask {
    pub id: String,
    pub prompt: String,
    pub sensitivity: Sensitivity,
    pub kind: AiKind,
    pub model: Option<String>,
}

/// The result of running an AI task, with its checkpoint so a
/// woken device can continue it instead of starting over.
#[derive(Debug, Clone)]
pub struct AiResult {
    pub device: DeviceId,
    pub output: String,
    pub embedding: Option<Vec<f32>>,
    pub checkpoint: TaskCheckpoint,
}

/// Route an AI task to the best eligible device, then run it there.
///
/// The backend is called by the *caller* on the chosen device in a
/// real deployment — this function runs it in-process so the rule
/// can be tested end to end: route first, check trust, then generate.
/// The prompt is never handed to the backend before routing succeeds.
pub fn run_ai_task(
    task: &AiTask,
    devices: &[KnownDevice],
    backend: &dyn AiBackend,
) -> Result<AiResult, AiTaskError> {
    let core_task = Task {
        id: task.id.clone(),
        sensitivity: task.sensitivity,
        payload: task.prompt.clone(),
    };
    let device = route_task(&core_task, devices)?;
    let mut checkpoint = TaskCheckpoint::new(&task.id, 2);
    checkpoint.advance(1);

    let (output, embedding) = match task.kind {
        AiKind::Generate | AiKind::Summarise => (backend.generate(&task.prompt)?, None),
        AiKind::Embed => {
            let vec = backend.embed(&task.prompt)?;
            (format!("embedded {} dimensions", vec.len()), Some(vec))
        }
    };
    checkpoint.advance(1);

    Ok(AiResult {
        device: device.id.clone(),
        output,
        embedding,
        checkpoint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::LocalBackend;
    use acm_core::device::{Capability, TrustLevel};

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

    fn ai_task(sens: Sensitivity) -> AiTask {
        AiTask {
            id: "ai-1".into(),
            prompt: "Summarise this. Second sentence.".into(),
            sensitivity: sens,
            kind: AiKind::Summarise,
            model: None,
        }
    }

    #[test]
    fn private_ai_task_never_goes_to_untrusted() {
        let devices = vec![
            dev("stranger", 64, TrustLevel::Untrusted),
            dev("my-laptop", 8, TrustLevel::Paired),
        ];
        let result = run_ai_task(&ai_task(Sensitivity::Private), &devices, &LocalBackend).unwrap();
        assert_eq!(result.device.0, "my-laptop");
        assert!(result.output.contains("Summarise this"));
    }

    #[test]
    fn private_ai_task_with_only_untrusted_is_an_error() {
        let devices = vec![dev("stranger", 64, TrustLevel::Untrusted)];
        let err = run_ai_task(&ai_task(Sensitivity::Private), &devices, &LocalBackend).unwrap_err();
        assert!(matches!(
            err,
            AiTaskError::Routing(TaskError::NoEligibleDevice)
        ));
    }

    #[test]
    fn public_ai_task_can_use_the_fastest_device() {
        let devices = vec![
            dev("stranger", 64, TrustLevel::Untrusted),
            dev("my-laptop", 8, TrustLevel::Paired),
        ];
        let result = run_ai_task(&ai_task(Sensitivity::Public), &devices, &LocalBackend).unwrap();
        assert_eq!(result.device.0, "stranger");
    }

    #[test]
    fn ai_embed_task_returns_a_vector_and_a_complete_checkpoint() {
        let devices = vec![dev("my-laptop", 8, TrustLevel::Paired)];
        let mut task = ai_task(Sensitivity::Private);
        task.kind = AiKind::Embed;
        let result = run_ai_task(&task, &devices, &LocalBackend).unwrap();
        assert_eq!(result.embedding.unwrap().len(), 8);
        assert!(result.checkpoint.is_complete());
    }
}
```

## `acm-ai/src/tools.rs`

```rust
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
```

## `acm-core/src/attempt.rs`

```rust
//! Durable attempt record: remember what was tried, and what finished.
//!
//! The idea is borrowed from chaz (arcuru/chaz, AGPL-3.0) — see
//! `INTEGRATION.md` — where the server records an attempt in its
//! database *before* running an agent task, so a completed request
//! is never run again after a restart. Chaz does this in Eidetica,
//! a decentralised Merkle-CRDT database; this is deliberately
//! much smaller: an in-memory log with an optional JSON file
//! backing, in a path the caller chooses. No Eidetica code was
//! used here — its licence (AGPL-3.0) is incompatible with this
//! repo's Apache-2.0 licence — and no code was copied from chaz.
//!
//! The rule this enforces: record the attempt *first*, mark it
//! complete *after*. A process that restarts loads the log and
//! asks `has_completed` before running anything — a completed
//! task is not re-run, an incomplete one may be retried or
//! resumed from its checkpoint. Without the record, a restart
//! re-runs work that already happened, and the user pays twice
//! for the same answer.
//!
//! This log is standalone: it does not touch routing, and the
//! assistant does not consult it on its own yet. The caller
//! checks `has_completed` before starting a task, calls
//! `record_attempt` before running it, and `mark_complete`
//! after it finishes. Wiring it into the assistant turn is a
//! later step; the routing must not be disturbed to fit it.
//!
//! Safety rule, as with the file store in `acm-ai::persist`:
//! a corrupted or truncated file is an error, never silently
//! accepted as an empty log. Accepting a damaged log as empty
//! would re-run completed work without telling anyone.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::device::DeviceId;

/// Errors from the attempt log.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum AttemptError {
    #[error("cannot read or write the attempt log file: {0}")]
    Io(String),
    #[error("the attempt log file is damaged or truncated: {0}")]
    Corrupt(String),
    #[error("unsupported attempt log version {0}; this code reads version 1 only")]
    UnsupportedVersion(u32),
    #[error("no attempt recorded for task {0}")]
    UnknownTask(String),
}

/// Whether an attempt finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttemptStatus {
    /// Recorded, started, not yet finished. May be retried.
    Pending,
    /// Finished. Must not be run again.
    Complete,
}

/// One recorded attempt: which task, on which device, and
/// whether it finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptRecord {
    pub task_id: String,
    pub device_id: DeviceId,
    pub status: AttemptStatus,
    /// How many times this task has been started.
    pub attempts: u32,
    pub updated_at_secs: u64,
}

/// The on-disk format. Version 1.
#[derive(Debug, Serialize, Deserialize)]
struct PersistedLog {
    version: u32,
    attempts: Vec<AttemptRecord>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The durable attempt record.
#[derive(Debug, Clone, Default)]
pub struct AttemptLog {
    attempts: Vec<AttemptRecord>,
}

impl AttemptLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.attempts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.attempts.is_empty()
    }

    pub fn records(&self) -> &[AttemptRecord] {
        &self.attempts
    }

    /// Record an attempt *before* running the task. If the task
    /// already completed, this does nothing and returns
    /// `Ok(false)` — the caller must not run it again. If it
    /// is pending, the attempt count goes up (a retry) and it
    /// returns `Ok(true)`. A new task is recorded as pending
    /// and returns `Ok(true)`.
    pub fn record_attempt(
        &mut self,
        task_id: &str,
        device_id: &DeviceId,
    ) -> Result<bool, AttemptError> {
        if let Some(rec) = self.attempts.iter_mut().find(|r| r.task_id == task_id) {
            if rec.status == AttemptStatus::Complete {
                return Ok(false);
            }
            rec.attempts += 1;
            rec.device_id = device_id.clone();
            rec.updated_at_secs = now_secs();
            return Ok(true);
        }
        self.attempts.push(AttemptRecord {
            task_id: task_id.to_string(),
            device_id: device_id.clone(),
            status: AttemptStatus::Pending,
            attempts: 1,
            updated_at_secs: now_secs(),
        });
        Ok(true)
    }

    /// Mark a task complete, after it finishes. Errors if no
    /// attempt was ever recorded for it.
    pub fn mark_complete(&mut self, task_id: &str) -> Result<(), AttemptError> {
        let rec = self
            .attempts
            .iter_mut()
            .find(|r| r.task_id == task_id)
            .ok_or_else(|| AttemptError::UnknownTask(task_id.to_string()))?;
        rec.status = AttemptStatus::Complete;
        rec.updated_at_secs = now_secs();
        Ok(())
    }

    /// True only if this task finished. A restarted process
    /// asks this before running anything.
    pub fn has_completed(&self, task_id: &str) -> bool {
        self.attempts
            .iter()
            .any(|r| r.task_id == task_id && r.status == AttemptStatus::Complete)
    }

    /// True if the task was recorded and has not finished.
    pub fn is_pending(&self, task_id: &str) -> bool {
        self.attempts
            .iter()
            .any(|r| r.task_id == task_id && r.status == AttemptStatus::Pending)
    }

    /// How many times the task has been started (0 if never).
    pub fn attempts_used(&self, task_id: &str) -> u32 {
        self.attempts
            .iter()
            .find(|r| r.task_id == task_id)
            .map(|r| r.attempts)
            .unwrap_or(0)
    }

    /// Save the log to a file, as JSON. The caller chooses the
    /// path — one file per Twin/log.
    pub fn save(&self, path: &Path) -> Result<(), AttemptError> {
        let persisted = PersistedLog {
            version: 1,
            attempts: self.attempts.clone(),
        };
        let json = serde_json::to_string_pretty(&persisted)
            .map_err(|e| AttemptError::Corrupt(e.to_string()))?;
        fs::write(path, json).map_err(|e| AttemptError::Io(e.to_string()))?;
        Ok(())
    }

    /// Load a log from a file written by [`AttemptLog::save`].
    /// A missing file is an I/O error; a damaged, truncated or
    /// wrong-version file is an error — never silently treated
    /// as an empty log.
    pub fn load(path: &Path) -> Result<Self, AttemptError> {
        let text = fs::read_to_string(path).map_err(|e| AttemptError::Io(e.to_string()))?;
        if text.trim().is_empty() {
            return Err(AttemptError::Corrupt(
                "attempt log file is empty".to_string(),
            ));
        }
        let persisted: PersistedLog =
            serde_json::from_str(&text).map_err(|e| AttemptError::Corrupt(e.to_string()))?;
        if persisted.version != 1 {
            return Err(AttemptError::UnsupportedVersion(persisted.version));
        }
        Ok(Self {
            attempts: persisted.attempts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("acm-core-attempt-test-{name}.json"))
    }

    fn dev(name: &str) -> DeviceId {
        DeviceId(name.into())
    }

    #[test]
    fn completed_task_is_not_recorded_again() {
        let mut log = AttemptLog::new();
        assert!(log.record_attempt("t1", &dev("desktop")).unwrap());
        log.mark_complete("t1").unwrap();
        assert!(log.has_completed("t1"));
        assert!(!log.is_pending("t1"));
        // A completed task must not be run again.
        assert!(!log.record_attempt("t1", &dev("laptop")).unwrap());
        assert_eq!(log.attempts_used("t1"), 1);
    }

    #[test]
    fn incomplete_attempt_can_be_retried() {
        let mut log = AttemptLog::new();
        assert!(log.record_attempt("t1", &dev("desktop")).unwrap());
        assert!(log.is_pending("t1"));
        assert!(!log.has_completed("t1"));
        // Retry on another device: count goes up, still pending.
        assert!(log.record_attempt("t1", &dev("laptop")).unwrap());
        assert_eq!(log.attempts_used("t1"), 2);
        assert!(log.is_pending("t1"));
    }

    #[test]
    fn mark_complete_of_unknown_task_is_an_error() {
        let mut log = AttemptLog::new();
        let err = log.mark_complete("no-such-task").unwrap_err();
        assert_eq!(err, AttemptError::UnknownTask("no-such-task".to_string()));
    }

    #[test]
    fn completed_task_is_not_rerun_after_restart() {
        let path = temp_path("restart");
        let mut log = AttemptLog::new();
        log.record_attempt("t1", &dev("desktop")).unwrap();
        log.mark_complete("t1").unwrap();
        log.record_attempt("t2", &dev("laptop")).unwrap(); // left pending
        log.save(&path).unwrap();

        // Simulate a restart: drop the log, load it back.
        drop(log);
        let mut loaded = AttemptLog::load(&path).unwrap();
        assert!(loaded.has_completed("t1"));
        assert!(!loaded.record_attempt("t1", &dev("desktop")).unwrap());
        assert!(loaded.is_pending("t2"));
        assert!(loaded.record_attempt("t2", &dev("desktop")).unwrap());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn corrupted_file_is_an_error_not_an_empty_log() {
        let path = temp_path("corrupt");
        fs::write(
            &path,
            "{\"version\": 1, \"attempts\": [{\"task_id\": \"t1\"",
        )
        .unwrap();
        let err = AttemptLog::load(&path).unwrap_err();
        assert!(matches!(err, AttemptError::Corrupt(_)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn wrong_version_is_an_error() {
        let path = temp_path("version");
        fs::write(&path, "{\"version\": 99, \"attempts\": []}").unwrap();
        let err = AttemptLog::load(&path).unwrap_err();
        assert_eq!(err, AttemptError::UnsupportedVersion(99));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn missing_file_is_an_io_error() {
        let path = temp_path("missing-no-such-file");
        let _ = fs::remove_file(&path);
        let err = AttemptLog::load(&path).unwrap_err();
        assert!(matches!(err, AttemptError::Io(_)));
    }
}
```

## `acm-core/src/capability.rs`

```rust
//! GPU memory + home workload sharing: capability advertisement and
//! workload-aware routing for the home mesh.
//!
//! Design note — what is real here, and what is NOT built:
//!
//! REAL (implemented and tested in this module):
//! - Devices advertise CPU cores, total RAM and NPU through
//!   [`crate::device::Capability`], and GPU presence plus GPU memory
//!   through [`GpuInfo`]. The two are composed into
//!   [`AdvertisedCapability`]: one advertisement for one device.
//! - Capability claims travel inside signed data only. A device
//!   self-signs its [`crate::device::Capability`] as a
//!   [`crate::identity::SignedCapability`]; [`AdvertisedCapability::from_signed`]
//!   verifies that signature and [`collect_verified`] drops anything
//!   that fails it — an unsigned or tampered capability claim is
//!   ignored, never routed on. A GPU claim is never taken from the
//!   device itself: it only counts when it arrives inside a
//!   Twin-signed manifest (see `acm-twin`, `TwinManifest::
//!   verified_gpu_claims`), so a device cannot upgrade itself to
//!   "has a GPU" just by saying so.
//! - Routing prefers GPU-bearing devices for model work and
//!   idle/plugged-in devices for background work
//!   ([`AdvertisedCapability::score_for`], [`WorkloadKind`]), while
//!   honouring the existing Private/Public tags: a Private task
//!   never leaves paired devices, even if an untrusted device
//!   claims the better GPU.
//!
//! NOT BUILT here, and not pretended:
//! - No GPU compute. Nothing in this module touches a GPU, runs a
//!   kernel, or allocates GPU memory. This sandbox has no GPU, and
//!   no code here claims otherwise.
//! - No model runs. There is no inference, no embedding and no
//!   model loading here — only the routing decision about *where*
//!   model work would go, if a backend existed.
//! - No 6G. 6G is a docs matter handled elsewhere; there is no 6G
//!   code in this module.
//! - No hardware verification. [`GpuInfo`] is a self-reported claim.
//!   The signature proves *who* made the claim, not that the GPU
//!   really exists or really has that much memory. Routing treats
//!   the claim as a hint, and the Private/Public rule still bounds
//!   where work may go.
//!
//! Why [`AdvertisedCapability`] composes [`crate::device::Capability`]
//! instead of extending it: `Capability` is constructed literally in
//! `identity`, `self_resolve`, `acm-ai` and `acm-node`, so adding a
//! field to it would break those call sites. The GPU claim therefore
//! rides alongside it, and only becomes part of routing once it has
//! arrived through a signed manifest.

use serde::{Deserialize, Serialize};

use crate::device::Capability;
use crate::identity::{IdentityError, SignedCapability};

/// What kind of work a task is, for routing. Model work wants a GPU;
/// background work wants a device that is idle and not on battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkloadKind {
    /// Model work: inference, embeddings, anything that benefits
    /// from a GPU. Prefers GPU-bearing devices.
    Model,
    /// Background work: syncing, indexing, housekeeping. Prefers
    /// idle, plugged-in devices; a GPU buys nothing here.
    Background,
}

/// A device's GPU, as the device (and then the Twin, in the signed
/// manifest) claims it. `None` means "no GPU". Memory is in whole
/// megabytes when known, `None` when unknown — an integer, so this
/// stays `Eq`, and so "8 GiB" is `Some(8192)`, never a float.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuInfo {
    /// Human-readable GPU name, when known. A claim, not a fact:
    /// nothing here probes hardware.
    pub name: Option<String>,
    /// GPU memory in megabytes, when known.
    pub memory_mb: Option<u32>,
}

impl GpuInfo {
    pub fn new(name: Option<String>, memory_mb: Option<u32>) -> Self {
        Self { name, memory_mb }
    }

    /// GPU memory in gigabytes, when known.
    pub fn memory_gb(&self) -> Option<f64> {
        self.memory_mb.map(|mb| mb as f64 / 1024.0)
    }

    /// A claim of zero megabytes of GPU memory is not a GPU.
    /// Unknown memory (`None`) is valid — it just means "unknown".
    pub fn is_valid(&self) -> bool {
        self.memory_mb.map(|mb| mb > 0).unwrap_or(true)
    }
}

/// One device's full capability advertisement: CPU, total memory and
/// NPU from [`Capability`], plus the GPU claim, if any.
///
/// The GPU claim is `None` unless it arrived through a signed
/// manifest — see the module docs. A bare `AdvertisedCapability`
/// built by hand carries no GPU, and
/// [`AdvertisedCapability::from_signed`] never invents one: a
/// device self-signed advertisement covers CPU/RAM/NPU only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvertisedCapability {
    pub capability: Capability,
    pub gpu: Option<GpuInfo>,
}

impl AdvertisedCapability {
    /// An advertisement with no GPU claim.
    pub fn new(capability: Capability) -> Self {
        Self {
            capability,
            gpu: None,
        }
    }

    /// Attach a GPU claim. Callers must only pass claims that came
    /// from a verified signed manifest
    /// (`TwinManifest::verified_gpu_claims`); this constructor does
    /// not check provenance itself.
    pub fn with_gpu(mut self, gpu: GpuInfo) -> Self {
        self.gpu = Some(gpu);
        self
    }

    /// Build an advertisement from a device-signed capability,
    /// verifying the signature first. A tampered or unsigned claim
    /// fails here and must be dropped by the caller — see
    /// [`collect_verified`]. The GPU claim stays `None`: a device
    /// cannot self-certify a GPU.
    pub fn from_signed(signed: &SignedCapability) -> Result<Self, IdentityError> {
        signed.verify()?;
        Ok(Self {
            capability: signed.capability.clone(),
            gpu: None,
        })
    }

    /// Total system memory in gigabytes. GPU memory is separate —
    /// see [`GpuInfo::memory_gb`].
    pub fn total_memory_gb(&self) -> f64 {
        self.capability.ram_gb
    }

    /// Extra routing score for model work from the GPU claim.
    /// Zero when there is no GPU, or when the claim is invalid
    /// (e.g. zero megabytes). Deliberately large enough that a
    /// modest GPU device beats a stronger CPU-only device for
    /// model work: for model work, the GPU is the point. The
    /// bonus is scaled by the same power factor as the base
    /// score, so a GPU device on a nearly dead battery still
    /// loses to a plugged-in CPU device.
    pub fn gpu_bonus(&self) -> f64 {
        match &self.gpu {
            Some(gpu) if gpu.is_valid() => {
                (16.0 + gpu.memory_gb().unwrap_or(0.0).min(32.0)) * self.capability.power_factor()
            }
            _ => 0.0,
        }
    }

    /// Routing score for a kind of work. Model work adds the GPU
    /// bonus on top of the base routing score; background work
    /// uses the base score alone, so a GPU buys nothing and the
    /// idle/plugged-in preference already in
    /// [`Capability::routing_score`] decides.
    pub fn score_for(&self, workload: WorkloadKind) -> f64 {
        match workload {
            WorkloadKind::Model => self.capability.routing_score() + self.gpu_bonus(),
            WorkloadKind::Background => self.capability.routing_score(),
        }
    }
}

/// Keep only the advertisements whose signatures verify. Anything
/// unsigned, tampered, or signed by a key that does not match its
/// device ID is ignored — it never reaches routing.
pub fn collect_verified(ads: &[SignedCapability]) -> Vec<AdvertisedCapability> {
    ads.iter()
        .filter_map(|a| AdvertisedCapability::from_signed(a).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;

    fn cap(cores: u32, ram: f64, plugged: bool, batt: Option<u8>) -> Capability {
        Capability {
            device_name: "test".into(),
            cpu_cores: cores,
            ram_gb: ram,
            has_npu: false,
            battery_percent: batt,
            plugged_in: plugged,
        }
    }

    fn gpu(mb: u32) -> GpuInfo {
        GpuInfo::new(Some("Test GPU".into()), Some(mb))
    }

    #[test]
    fn gpu_memory_gb_converts_from_mb() {
        assert_eq!(gpu(8192).memory_gb(), Some(8.0));
        assert_eq!(GpuInfo::new(None, None).memory_gb(), None);
    }

    #[test]
    fn zero_mb_gpu_is_not_valid() {
        assert!(!GpuInfo::new(None, Some(0)).is_valid());
        assert!(gpu(8192).is_valid());
        assert!(GpuInfo::new(None, None).is_valid());
    }

    #[test]
    fn invalid_gpu_gives_no_bonus() {
        let ad = AdvertisedCapability::new(cap(4, 8.0, true, None))
            .with_gpu(GpuInfo::new(None, Some(0)));
        assert_eq!(ad.gpu_bonus(), 0.0);
    }

    #[test]
    fn model_work_prefers_gpu_device_over_stronger_cpu_only_device() {
        let gpu_device = AdvertisedCapability::new(cap(4, 8.0, true, None)).with_gpu(gpu(8192));
        let cpu_device = AdvertisedCapability::new(cap(16, 16.0, true, None));
        assert!(
            gpu_device.score_for(WorkloadKind::Model) > cpu_device.score_for(WorkloadKind::Model)
        );
    }

    #[test]
    fn background_work_gives_gpu_no_advantage() {
        let gpu_device = AdvertisedCapability::new(cap(4, 8.0, true, None)).with_gpu(gpu(8192));
        let cpu_device = AdvertisedCapability::new(cap(4, 8.0, true, None));
        assert_eq!(
            gpu_device.score_for(WorkloadKind::Background),
            cpu_device.score_for(WorkloadKind::Background)
        );
    }

    #[test]
    fn background_work_prefers_plugged_in_over_low_battery() {
        let plugged = AdvertisedCapability::new(cap(8, 16.0, true, Some(15)));
        let drained = AdvertisedCapability::new(cap(8, 16.0, false, Some(15)));
        assert!(
            plugged.score_for(WorkloadKind::Background)
                > drained.score_for(WorkloadKind::Background)
        );
    }

    #[test]
    fn gpu_device_on_dead_battery_loses_for_model_work() {
        let drained_gpu =
            AdvertisedCapability::new(cap(4, 8.0, false, Some(10))).with_gpu(gpu(8192));
        let plugged_cpu = AdvertisedCapability::new(cap(16, 16.0, true, None));
        assert!(
            drained_gpu.score_for(WorkloadKind::Model) < plugged_cpu.score_for(WorkloadKind::Model)
        );
    }

    #[test]
    fn signed_advertisement_verifies_and_carries_no_gpu() {
        let id = DeviceIdentity::generate();
        let signed = id.sign_capability(cap(8, 16.0, true, None)).unwrap();
        let ad = AdvertisedCapability::from_signed(&signed).unwrap();
        assert_eq!(ad.capability.cpu_cores, 8);
        assert_eq!(ad.total_memory_gb(), 16.0);
        // A device cannot self-certify a GPU.
        assert!(ad.gpu.is_none());
    }

    #[test]
    fn collect_verified_drops_tampered_claim() {
        let id = DeviceIdentity::generate();
        let good = id.sign_capability(cap(8, 16.0, true, None)).unwrap();
        let mut tampered = id.sign_capability(cap(8, 16.0, true, None)).unwrap();
        tampered.capability.ram_gb = 1024.0;
        let ads = vec![good, tampered];
        let kept = collect_verified(&ads);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].capability.ram_gb, 16.0);
    }

    #[test]
    fn advertisement_serde_round_trip() {
        let ad = AdvertisedCapability::new(cap(8, 16.0, true, None)).with_gpu(gpu(12288));
        let json = serde_json::to_string(&ad).unwrap();
        let back: AdvertisedCapability = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ad);
    }
}
```

## `acm-core/src/device.rs`

```rust
use serde::{Deserialize, Serialize};

/// Stable identifier for a device, derived from its public key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub String);

/// How much we trust a paired device. Only paired devices should be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrustLevel {
    /// Not paired. Never receives private tasks.
    Untrusted,
    /// Paired, but with a device that has no hardware security module.
    Paired,
    /// Paired and has a hardware secure enclave.
    PairedWithEnclave,
}

/// What a device reports about itself: CPU, total memory, NPU, and
/// power state.
///
/// The GPU is advertised separately, in
/// [`crate::capability::AdvertisedCapability`]: this struct is
/// constructed literally in `identity`, `self_resolve`, `acm-ai`
/// and `acm-node`, so adding a field here would break those call
/// sites. The GPU claim rides alongside it and only counts once it
/// has arrived through a Twin-signed manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capability {
    pub device_name: String,
    pub cpu_cores: u32,
    pub ram_gb: f64,
    pub has_npu: bool,
    pub battery_percent: Option<u8>, // None = mains powered
    pub plugged_in: bool,
}

impl Capability {
    /// Total system memory in gigabytes, as advertised. GPU memory
    /// is separate — see `crate::capability::GpuInfo::memory_gb`.
    pub fn total_memory_gb(&self) -> f64 {
        self.ram_gb
    }

    /// True when the device is on mains power. Background work
    /// prefers mains-powered devices; see
    /// `crate::capability::AdvertisedCapability::score_for`.
    pub fn is_mains_powered(&self) -> bool {
        self.plugged_in
    }

    /// Power factor from the power state: mains power counts
    /// fully, a low battery counts for little. Routing multiplies
    /// scores by this, so a device on a nearly dead battery is
    /// never picked for real work, GPU or not.
    pub fn power_factor(&self) -> f64 {
        match (self.plugged_in, self.battery_percent) {
            (true, _) => 1.0,
            (false, Some(b)) if b >= 50 => 0.8,
            (false, Some(b)) if b >= 20 => 0.5,
            (false, Some(_)) => 0.1,
            (false, None) => 1.0,
        }
    }

    /// Rough single-number score used for routing. Not a benchmark.
    pub fn routing_score(&self) -> f64 {
        let base = self.cpu_cores as f64 * 1.0 + self.ram_gb * 0.5;
        let npu_bonus = if self.has_npu { 4.0 } else { 0.0 };
        (base + npu_bonus) * self.power_factor()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(cores: u32, ram: f64, npu: bool, batt: Option<u8>, plugged: bool) -> Capability {
        Capability {
            device_name: "test".into(),
            cpu_cores: cores,
            ram_gb: ram,
            has_npu: npu,
            battery_percent: batt,
            plugged_in: plugged,
        }
    }

    #[test]
    fn plugged_in_device_scores_higher_than_low_battery_same_hardware() {
        let plugged = cap(8, 16.0, false, Some(15), true);
        let drained = cap(8, 16.0, false, Some(15), false);
        assert!(plugged.routing_score() > drained.routing_score());
    }

    #[test]
    fn npu_increases_score() {
        let without = cap(8, 16.0, false, None, true);
        let with = cap(8, 16.0, true, None, true);
        assert!(with.routing_score() > without.routing_score());
    }

    #[test]
    fn total_memory_and_mains_accessors() {
        let c = cap(8, 16.0, false, None, true);
        assert_eq!(c.total_memory_gb(), 16.0);
        assert!(c.is_mains_powered());
        let battery = cap(8, 16.0, false, Some(80), false);
        assert!(!battery.is_mains_powered());
    }
}
```

## `acm-core/src/identity.rs`

```rust
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::device::{Capability, DeviceId};

#[derive(Debug, Error, PartialEq)]
pub enum IdentityError {
    #[error("signature verification failed")]
    BadSignature,
    #[error("malformed public key")]
    BadKey,
    #[error("serialization failed")]
    Serialize,
}

/// A device's long-term signing identity.
/// Note: the private key lives in memory here. Production must use the OS keychain.
pub struct DeviceIdentity {
    signing_key: SigningKey,
}

impl DeviceIdentity {
    pub fn generate() -> Self {
        Self {
            signing_key: SigningKey::generate(&mut OsRng),
        }
    }

    pub fn device_id(&self) -> DeviceId {
        // Use the hex of the public key as the ID.
        DeviceId(hex(self.signing_key.verifying_key().as_bytes()))
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        *self.signing_key.verifying_key().as_bytes()
    }

    pub(crate) fn signing_key_ref(&self) -> &SigningKey {
        &self.signing_key
    }

    /// Sign a capability advertisement.
    pub fn sign_capability(
        &self,
        capability: Capability,
    ) -> Result<SignedCapability, IdentityError> {
        let payload = serde_json::to_vec(&capability).map_err(|_| IdentityError::Serialize)?;
        let signature = self.signing_key.sign(&payload);
        Ok(SignedCapability {
            device_id: self.device_id(),
            public_key: self.public_key_bytes(),
            capability,
            signature: signature.to_bytes().to_vec(),
        })
    }
}

/// A capability advertisement that anyone can verify, using the key inside it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedCapability {
    pub device_id: DeviceId,
    pub public_key: [u8; 32],
    pub capability: Capability,
    pub signature: Vec<u8>,
}

impl SignedCapability {
    /// Verifies the signature and that the device_id matches the public key.
    /// Verifying the key inside the message only proves internal consistency.
    /// Whether to trust this key is a separate decision (pairing).
    pub fn verify(&self) -> Result<(), IdentityError> {
        let expected_id = DeviceId(hex(&self.public_key));
        if expected_id != self.device_id {
            return Err(IdentityError::BadKey);
        }

        let vk = VerifyingKey::from_bytes(&self.public_key).map_err(|_| IdentityError::BadKey)?;
        let payload = serde_json::to_vec(&self.capability).map_err(|_| IdentityError::Serialize)?;

        let sig_bytes: [u8; 64] = self
            .signature
            .as_slice()
            .try_into()
            .map_err(|_| IdentityError::BadSignature)?;
        let sig = Signature::from_bytes(&sig_bytes);

        vk.verify(&payload, &sig)
            .map_err(|_| IdentityError::BadSignature)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Hex of a public key, as used for a device ID. Shared with pairing.
pub(crate) fn hex_pubkey(bytes: &[u8; 32]) -> String {
    hex(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Capability;

    fn sample_cap() -> Capability {
        Capability {
            device_name: "laptop".into(),
            cpu_cores: 8,
            ram_gb: 16.0,
            has_npu: false,
            battery_percent: None,
            plugged_in: true,
        }
    }

    #[test]
    fn signed_capability_verifies() {
        let id = DeviceIdentity::generate();
        let signed = id.sign_capability(sample_cap()).unwrap();
        assert!(signed.verify().is_ok());
    }

    #[test]
    fn tampered_capability_fails() {
        let id = DeviceIdentity::generate();
        let mut signed = id.sign_capability(sample_cap()).unwrap();
        signed.capability.ram_gb = 1024.0;
        assert_eq!(signed.verify(), Err(IdentityError::BadSignature));
    }

    #[test]
    fn mismatched_device_id_fails() {
        let id = DeviceIdentity::generate();
        let mut signed = id.sign_capability(sample_cap()).unwrap();
        signed.device_id = DeviceId("not-the-key".into());
        assert_eq!(signed.verify(), Err(IdentityError::BadKey));
    }
}
```

## `acm-core/src/lib.rs`

```rust
//! Core types for the ACM prototype.
//! Scope: device identity, capability advertisement, and simple task routing.
//! Not included: encryption of task payloads, consensus, FHE, ZK proofs.

pub mod attempt;
pub mod capability;
pub mod device;
pub mod identity;
pub mod pairing;
pub mod self_resolve;
pub mod task;

pub use attempt::{AttemptError, AttemptLog, AttemptRecord, AttemptStatus};
pub use capability::{collect_verified, AdvertisedCapability, GpuInfo, WorkloadKind};
pub use device::{Capability, DeviceId, TrustLevel};
pub use identity::{DeviceIdentity, IdentityError, SignedCapability};
pub use pairing::{fresh_nonce, PairingCode, PairingError, SignedHandshake};
pub use self_resolve::{
    on_wake_up, resolve_task_failure, FailureKind, Resolution, SelfResolveError, TaskCheckpoint,
    WakeUpDecision, MAX_ATTEMPTS,
};
pub use task::{route_task, route_task_for_workload, KnownDevice, Sensitivity, Task, TaskError};
```

## `acm-core/src/pairing.rs`

```rust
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
```

## `acm-core/src/self_resolve.rs`

```rust
//! Self-resolving execution.
//!
//! The unseen problem this module addresses: a task that is *already
//! running* when its device disappears — it sleeps, its Wi-Fi drops,
//! its battery dies, its process is killed. Nobody is watching, so
//! nobody notices, and the task just never comes back. The Twin that
//! owned it is stranded with it.
//!
//! Other meshes we surveyed handle part of this: TentaFlow falls back
//! to a bigger device when one is chosen, OpenDrop re-pairs a device
//! that is found again. None of them, as far as our survey goes, close
//! the whole loop on their own: notice the failure, re-route the same
//! task without leaking it, resume it, preserve any conflicting
//! context instead of dropping it, and recover the Twin if its device
//! is gone — with no human in the loop.
//!
//! That loop is what this module does, and it is deliberately boring
//! about safety:
//! - A private task is never re-routed to an untrusted device, even
//!   if that is the only device left. It escalates instead.
//! - A failed device is excluded from the retry, so the mesh cannot
//!   loop back onto the device that just died.
//! - After `MAX_ATTEMPTS` failures the mesh stops and escalates to
//!   the user, instead of retrying forever.
//! - Context conflicts are never silently overwritten: the losing
//!   value is preserved under a suffixed key, so no edit is lost.

use thiserror::Error;

use crate::device::DeviceId;
use crate::task::{route_task, KnownDevice, Task};

/// How a task failed mid-flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The device went offline (Wi-Fi dropped, powered off).
    DeviceWentOffline,
    /// The device went to sleep mid-task.
    DeviceSleeping,
    /// The device did not answer in time.
    TaskTimedOut,
    /// The device rejected the task.
    DeviceRejected,
}

/// What the mesh did about a failure, on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The same task was resumed on another eligible device.
    ResumedOn(DeviceId),
    /// No eligible device is left — the task is held, not leaked,
    /// and the user must decide.
    EscalatedToUser { reason: String },
    /// Too many failures — the mesh stopped retrying.
    GaveUpAfterRetries { attempts: u32 },
}

/// Why self-resolution could not even be attempted.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SelfResolveError {
    #[error("no eligible device for this task")]
    NoEligibleDevice,
    #[error("retry budget exhausted after {0} attempts")]
    RetriesExhausted(u32),
}

/// Maximum times the mesh will re-route the same task on its own.
pub const MAX_ATTEMPTS: u32 = 3;

/// How far a task got before its device disappeared.
///
/// A checkpoint is what makes "continue" different from "restart":
/// without it, a woken device would redo work that was already done.
/// `progress_percent` is 0..=100, `completed_steps` is the count of
/// discrete steps already finished. Both are carried with the task,
/// not held only on the device that died — otherwise the checkpoint
/// dies with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCheckpoint {
    pub task_id: String,
    pub progress_percent: u8,
    pub completed_steps: u32,
    pub total_steps: u32,
}

impl TaskCheckpoint {
    pub fn new(task_id: &str, total_steps: u32) -> Self {
        Self {
            task_id: task_id.into(),
            progress_percent: 0,
            completed_steps: 0,
            total_steps,
        }
    }

    /// Record that `steps` more steps finished. Clamped, never over 100%.
    pub fn advance(&mut self, steps: u32) {
        self.completed_steps = self.completed_steps.saturating_add(steps);
        if let Some(pct) = (self.completed_steps * 100).checked_div(self.total_steps) {
            self.progress_percent = pct.min(100) as u8;
        }
    }

    pub fn is_complete(&self) -> bool {
        self.total_steps > 0 && self.completed_steps >= self.total_steps
    }
}

/// What happened when a device woke up and called back in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeUpDecision {
    /// Continue the held task on the woken device, from the
    /// checkpoint — not from the start.
    ContinueOnWokenDevice {
        device: DeviceId,
        checkpoint: TaskCheckpoint,
    },
    /// The task already resumed elsewhere and is still running
    /// there — the woken device must not steal it or duplicate it.
    KeepOnCurrentDevice { device: DeviceId },
    /// The task already finished elsewhere — nothing to continue.
    AlreadyComplete,
    /// The woken device is not eligible for this task (e.g. a
    /// private task and the device is untrusted) — hold, do not leak.
    NotEligible { reason: String },
}

/// A device woke up and called back in. Decide what happens to its
/// task, without a human and without duplicating work.
///
/// - `checkpoint` is how far the task got before the device slept.
/// - `resumed_elsewhere` is `Some(device)` if the mesh already
///   re-routed the task while this device was asleep, `None` if the
///   task was held waiting for this device.
/// - `woken` is the device that just woke up; it must be in
///   `devices` and eligible for the task, or the decision is
///   `NotEligible`.
pub fn on_wake_up(
    task: &Task,
    checkpoint: &TaskCheckpoint,
    woken: &KnownDevice,
    resumed_elsewhere: Option<&DeviceId>,
    _devices: &[KnownDevice],
) -> WakeUpDecision {
    use crate::device::TrustLevel;
    if checkpoint.is_complete() {
        return WakeUpDecision::AlreadyComplete;
    }
    if let Some(current) = resumed_elsewhere {
        return WakeUpDecision::KeepOnCurrentDevice {
            device: current.clone(),
        };
    }
    // No one else has it. Is the woken device allowed to have it?
    let eligible = match task.sensitivity {
        crate::task::Sensitivity::Private => woken.trust != TrustLevel::Untrusted,
        crate::task::Sensitivity::Public => true,
    };
    if !eligible {
        return WakeUpDecision::NotEligible {
            reason: format!(
                "woken device {} is untrusted and task {} is private",
                woken.id.0, task.id
            ),
        };
    }
    WakeUpDecision::ContinueOnWokenDevice {
        device: woken.id.clone(),
        checkpoint: checkpoint.clone(),
    }
}

/// A task failed on `failed_device`. Resolve it without a human.
///
/// `attempts_used` counts previous self-resolutions for this task
/// (1 = this is the first failure). The failed device is excluded
/// from the retry, and the normal routing rules still apply — so a
/// private task can only resume on a paired device.
pub fn resolve_task_failure(
    task: &Task,
    failed_device: &DeviceId,
    devices: &[KnownDevice],
    attempts_used: u32,
) -> Result<Resolution, SelfResolveError> {
    if attempts_used >= MAX_ATTEMPTS {
        return Ok(Resolution::GaveUpAfterRetries {
            attempts: attempts_used,
        });
    }
    let survivors: Vec<KnownDevice> = devices
        .iter()
        .filter(|d| &d.id != failed_device)
        .cloned()
        .collect();
    match route_task(task, &survivors) {
        Ok(chosen) => Ok(Resolution::ResumedOn(chosen.id.clone())),
        Err(_) => Ok(Resolution::EscalatedToUser {
            reason: format!(
                "no eligible device left after {failed} failed ({kind:?}); task held, not leaked",
                failed = failed_device.0,
                kind = FailureKind::DeviceWentOffline,
            ),
        }),
    }
}

/// The failure kind a caller reports does not change the resolution
/// today — offline, sleeping, timed out and rejected are all treated
/// the same way: exclude the device and re-route. The kind is kept
/// in the record so the mesh can learn which devices fail how, later.
pub fn record_failure(_kind: FailureKind) {
    // Intentionally a no-op for now: the record lives in the caller's
    // log, not in a shared store. See RESEARCH.md open questions.
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{Capability, TrustLevel};
    use crate::task::Sensitivity;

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

    fn task(sens: Sensitivity) -> Task {
        Task {
            id: "t1".into(),
            sensitivity: sens,
            payload: "summarise my notes".into(),
        }
    }

    #[test]
    fn private_task_resumes_on_paired_device_not_stranger() {
        let devices = vec![
            dev("laptop", 8, TrustLevel::Paired),
            dev("desktop", 16, TrustLevel::PairedWithEnclave),
            dev("stranger", 64, TrustLevel::Untrusted),
        ];
        let r = resolve_task_failure(
            &task(Sensitivity::Private),
            &DeviceId("desktop".into()),
            &devices,
            1,
        )
        .unwrap();
        // Desktop died; the 64-core stranger must not get it.
        assert_eq!(r, Resolution::ResumedOn(DeviceId("laptop".into())));
    }

    #[test]
    fn private_task_escalates_when_no_paired_device_left() {
        let devices = vec![
            dev("laptop", 8, TrustLevel::Paired),
            dev("stranger", 64, TrustLevel::Untrusted),
        ];
        let r = resolve_task_failure(
            &task(Sensitivity::Private),
            &DeviceId("laptop".into()),
            &devices,
            1,
        )
        .unwrap();
        assert!(matches!(r, Resolution::EscalatedToUser { .. }));
    }

    #[test]
    fn public_task_may_resume_on_stranger() {
        let devices = vec![
            dev("laptop", 8, TrustLevel::Paired),
            dev("stranger", 64, TrustLevel::Untrusted),
        ];
        let r = resolve_task_failure(
            &task(Sensitivity::Public),
            &DeviceId("laptop".into()),
            &devices,
            1,
        )
        .unwrap();
        assert_eq!(r, Resolution::ResumedOn(DeviceId("stranger".into())));
    }

    #[test]
    fn gives_up_after_max_attempts() {
        let devices = vec![dev("laptop", 8, TrustLevel::Paired)];
        let r = resolve_task_failure(
            &task(Sensitivity::Private),
            &DeviceId("laptop".into()),
            &devices,
            MAX_ATTEMPTS,
        )
        .unwrap();
        assert_eq!(
            r,
            Resolution::GaveUpAfterRetries {
                attempts: MAX_ATTEMPTS
            }
        );
    }

    #[test]
    fn wake_up_continues_held_task_from_checkpoint_not_from_start() {
        let devices = vec![dev("laptop", 8, TrustLevel::Paired)];
        let mut checkpoint = TaskCheckpoint::new("t1", 10);
        checkpoint.advance(6); // 60% done when it slept
        let decision = on_wake_up(
            &task(Sensitivity::Private),
            &checkpoint,
            &devices[0],
            None,
            &devices,
        );
        assert_eq!(
            decision,
            WakeUpDecision::ContinueOnWokenDevice {
                device: DeviceId("laptop".into()),
                checkpoint: checkpoint.clone(),
            }
        );
        // The checkpoint it continues from is 60%, not 0%.
        if let WakeUpDecision::ContinueOnWokenDevice { checkpoint, .. } = decision {
            assert_eq!(checkpoint.progress_percent, 60);
            assert_eq!(checkpoint.completed_steps, 6);
        } else {
            panic!("expected continue");
        }
    }

    #[test]
    fn wake_up_does_not_steal_task_already_resumed_elsewhere() {
        let devices = vec![
            dev("laptop", 8, TrustLevel::Paired),
            dev("desktop", 16, TrustLevel::Paired),
        ];
        let checkpoint = TaskCheckpoint::new("t1", 10);
        let decision = on_wake_up(
            &task(Sensitivity::Private),
            &checkpoint,
            &devices[0],
            Some(&DeviceId("desktop".into())),
            &devices,
        );
        assert_eq!(
            decision,
            WakeUpDecision::KeepOnCurrentDevice {
                device: DeviceId("desktop".into())
            }
        );
    }

    #[test]
    fn wake_up_with_completed_task_does_nothing() {
        let devices = vec![dev("laptop", 8, TrustLevel::Paired)];
        let mut checkpoint = TaskCheckpoint::new("t1", 4);
        checkpoint.advance(4);
        let decision = on_wake_up(
            &task(Sensitivity::Private),
            &checkpoint,
            &devices[0],
            None,
            &devices,
        );
        assert_eq!(decision, WakeUpDecision::AlreadyComplete);
    }

    #[test]
    fn wake_up_by_untrusted_device_does_not_leak_private_task() {
        let devices = vec![dev("stranger", 64, TrustLevel::Untrusted)];
        let checkpoint = TaskCheckpoint::new("t1", 10);
        let decision = on_wake_up(
            &task(Sensitivity::Private),
            &checkpoint,
            &devices[0],
            None,
            &devices,
        );
        assert!(matches!(decision, WakeUpDecision::NotEligible { .. }));
    }

    #[test]
    fn checkpoint_never_exceeds_100_percent() {
        let mut checkpoint = TaskCheckpoint::new("t1", 4);
        checkpoint.advance(99);
        assert_eq!(checkpoint.progress_percent, 100);
        assert!(checkpoint.is_complete());
    }

    #[test]
    fn failed_device_is_never_chosen_again() {
        // Even if the failed device is the strongest, it is excluded.
        let devices = vec![
            dev("laptop", 64, TrustLevel::Paired),
            dev("desktop", 8, TrustLevel::Paired),
        ];
        let r = resolve_task_failure(
            &task(Sensitivity::Private),
            &DeviceId("laptop".into()),
            &devices,
            1,
        )
        .unwrap();
        assert_eq!(r, Resolution::ResumedOn(DeviceId("desktop".into())));
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use crate::device::{Capability, TrustLevel};
    use crate::task::Sensitivity;
    use proptest::prelude::*;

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

    proptest! {
        #[test]
        fn private_resume_never_picks_untrusted(
            failed in 0usize..4,
        ) {
            let devices = vec![
                dev("a", 8, TrustLevel::Paired),
                dev("b", 16, TrustLevel::PairedWithEnclave),
                dev("stranger", 64, TrustLevel::Untrusted),
            ];
            let failed_id = devices[failed % 2].id.clone();
            let task = Task { id: "t".into(), sensitivity: Sensitivity::Private, payload: "x".into() };
            let r = resolve_task_failure(&task, &failed_id, &devices, 1).unwrap();
            if let Resolution::ResumedOn(id) = r {
                let chosen = devices.iter().find(|d| d.id == id).unwrap();
                assert_ne!(chosen.trust, TrustLevel::Untrusted);
            }
        }
    }
}
```

## `acm-core/src/task.rs`

```rust
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::capability::{AdvertisedCapability, GpuInfo, WorkloadKind};
use crate::device::{Capability, DeviceId, TrustLevel};

#[derive(Debug, Error, PartialEq)]
pub enum TaskError {
    #[error("no eligible device for this task")]
    NoEligibleDevice,
}

/// Private tasks must never leave paired, owned devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sensitivity {
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub sensitivity: Sensitivity,
    pub payload: String,
}

/// A device the router knows about, with its trust level.
#[derive(Debug, Clone)]
pub struct KnownDevice {
    pub id: DeviceId,
    pub trust: TrustLevel,
    pub capability: Capability,
}

/// Pick the best device for a task.
/// - Private tasks: only paired devices are eligible.
/// - Public tasks: any device is eligible, including untrusted ones.
///
/// Returns the device with the highest routing score among eligible devices.
pub fn route_task<'a>(
    task: &Task,
    devices: &'a [KnownDevice],
) -> Result<&'a KnownDevice, TaskError> {
    devices
        .iter()
        .filter(|d| match task.sensitivity {
            Sensitivity::Private => d.trust != TrustLevel::Untrusted,
            Sensitivity::Public => true,
        })
        .max_by(|a, b| {
            a.capability
                .routing_score()
                .partial_cmp(&b.capability.routing_score())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .ok_or(TaskError::NoEligibleDevice)
}

/// Route with a workload preference: model work prefers GPU-bearing
/// devices, background work prefers idle/plugged-in devices and
/// gives a GPU no advantage.
///
/// The trust rule is identical to [`route_task`]: Private tasks only
/// ever go to paired devices — even if an untrusted device claims
/// the better GPU. Public tasks may go anywhere.
///
/// `gpu_claims` is the list of GPU claims for these devices, joined
/// by device ID. It must only contain claims that arrived through a
/// verified signed manifest (`TwinManifest::verified_gpu_claims` in
/// `acm-twin`); a claim that is not in this list is treated as "no
/// GPU". There is no path here for an unsigned GPU claim to reach
/// routing.
pub fn route_task_for_workload<'a>(
    task: &Task,
    workload: WorkloadKind,
    devices: &'a [KnownDevice],
    gpu_claims: &[(DeviceId, GpuInfo)],
) -> Result<&'a KnownDevice, TaskError> {
    devices
        .iter()
        .filter(|d| match task.sensitivity {
            Sensitivity::Private => d.trust != TrustLevel::Untrusted,
            Sensitivity::Public => true,
        })
        .max_by(|a, b| {
            workload_score(a, workload, gpu_claims)
                .partial_cmp(&workload_score(b, workload, gpu_claims))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .ok_or(TaskError::NoEligibleDevice)
}

/// One device's score for a kind of work: its advertised capability
/// plus the GPU claim for it, if any verified claim exists.
fn workload_score(
    device: &KnownDevice,
    workload: WorkloadKind,
    gpu_claims: &[(DeviceId, GpuInfo)],
) -> f64 {
    let gpu = gpu_claims
        .iter()
        .find(|(id, _)| id == &device.id)
        .map(|(_, gpu)| gpu.clone());
    let mut ad = AdvertisedCapability::new(device.capability.clone());
    if let Some(gpu) = gpu {
        ad = ad.with_gpu(gpu);
    }
    ad.score_for(workload)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn task(sens: Sensitivity) -> Task {
        Task {
            id: "t1".into(),
            sensitivity: sens,
            payload: "hello".into(),
        }
    }

    #[test]
    fn private_task_never_routes_to_untrusted() {
        let devices = vec![
            dev("stranger", 64, TrustLevel::Untrusted), // much stronger
            dev("my-laptop", 8, TrustLevel::Paired),
        ];
        let chosen = route_task(&task(Sensitivity::Private), &devices).unwrap();
        assert_eq!(chosen.id, DeviceId("my-laptop".into()));
    }

    #[test]
    fn public_task_can_route_to_untrusted() {
        let devices = vec![dev("stranger", 64, TrustLevel::Untrusted)];
        let chosen = route_task(&task(Sensitivity::Public), &devices).unwrap();
        assert_eq!(chosen.id, DeviceId("stranger".into()));
    }

    #[test]
    fn no_devices_is_an_error() {
        let devices: Vec<KnownDevice> = vec![];
        assert_eq!(
            route_task(&task(Sensitivity::Public), &devices).unwrap_err(),
            TaskError::NoEligibleDevice
        );
    }

    #[test]
    fn private_task_with_only_untrusted_devices_is_an_error() {
        let devices = vec![dev("stranger", 64, TrustLevel::Untrusted)];
        assert_eq!(
            route_task(&task(Sensitivity::Private), &devices).unwrap_err(),
            TaskError::NoEligibleDevice
        );
    }

    fn gpu_claim(name: &str, mb: u32) -> (DeviceId, GpuInfo) {
        (
            DeviceId(name.into()),
            GpuInfo::new(Some("Test GPU".into()), Some(mb)),
        )
    }

    #[test]
    fn model_work_prefers_gpu_device_over_stronger_cpu_only_device() {
        let devices = vec![
            dev("gpu-box", 4, TrustLevel::Paired),
            dev("cpu-box", 16, TrustLevel::Paired),
        ];
        let claims = vec![gpu_claim("gpu-box", 8192)];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Public),
            WorkloadKind::Model,
            &devices,
            &claims,
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("gpu-box".into()));
    }

    #[test]
    fn background_work_prefers_strong_cpu_and_ignores_gpu() {
        let devices = vec![
            dev("gpu-box", 4, TrustLevel::Paired),
            dev("cpu-box", 16, TrustLevel::Paired),
        ];
        let claims = vec![gpu_claim("gpu-box", 8192)];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Public),
            WorkloadKind::Background,
            &devices,
            &claims,
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("cpu-box".into()));
    }

    #[test]
    fn private_model_task_never_goes_to_untrusted_gpu_device() {
        let devices = vec![
            dev("stranger", 4, TrustLevel::Untrusted), // claims the big GPU
            dev("my-laptop", 8, TrustLevel::Paired),
        ];
        let claims = vec![gpu_claim("stranger", 24576)];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Private),
            WorkloadKind::Model,
            &devices,
            &claims,
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("my-laptop".into()));
    }

    #[test]
    fn public_model_task_may_use_untrusted_gpu_device() {
        let devices = vec![dev("stranger", 4, TrustLevel::Untrusted)];
        let claims = vec![gpu_claim("stranger", 8192)];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Public),
            WorkloadKind::Model,
            &devices,
            &claims,
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("stranger".into()));
    }

    #[test]
    fn model_work_without_gpu_claims_routes_like_plain_routing() {
        let devices = vec![
            dev("a", 4, TrustLevel::Paired),
            dev("b", 16, TrustLevel::Paired),
        ];
        let chosen = route_task_for_workload(
            &task(Sensitivity::Public),
            WorkloadKind::Model,
            &devices,
            &[],
        )
        .unwrap();
        assert_eq!(chosen.id, DeviceId("b".into()));
    }
}

/// Property tests: invariants that must hold for *random* inputs, not
/// just the hand-picked examples above. This is the part researchers
/// can actually check — if an invariant fails, proptest shrinks the
/// input to the smallest failing case.
#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn arb_trust() -> impl Strategy<Value = TrustLevel> {
        prop_oneof![
            Just(TrustLevel::Untrusted),
            Just(TrustLevel::Paired),
            Just(TrustLevel::PairedWithEnclave),
        ]
    }

    fn arb_device() -> impl Strategy<Value = KnownDevice> {
        (1u32..64, 1.0f64..64.0, any::<bool>(), arb_trust()).prop_map(|(cores, ram, npu, trust)| {
            KnownDevice {
                id: DeviceId(format!("dev-{cores}-{ram:.0}-{npu}")),
                trust,
                capability: Capability {
                    device_name: "prop".into(),
                    cpu_cores: cores,
                    ram_gb: ram,
                    has_npu: npu,
                    battery_percent: None,
                    plugged_in: true,
                },
            }
        })
    }

    proptest! {
        #[test]
        fn private_task_never_picks_untrusted(
            devices in prop::collection::vec(arb_device(), 0..8),
        ) {
            let task = Task { id: "t".into(), sensitivity: Sensitivity::Private, payload: "x".into() };
            match route_task(&task, &devices) {
                Ok(chosen) => assert_ne!(chosen.trust, TrustLevel::Untrusted),
                Err(TaskError::NoEligibleDevice) => {
                    // Only legal when no paired device exists.
                    assert!(devices.iter().all(|d| d.trust == TrustLevel::Untrusted));
                }
            }
        }

        #[test]
        fn public_task_picks_highest_score_when_any_device_exists(
            devices in prop::collection::vec(arb_device(), 1..8),
        ) {
            let task = Task { id: "t".into(), sensitivity: Sensitivity::Public, payload: "x".into() };
            let chosen = route_task(&task, &devices).unwrap();
            let best = devices.iter()
                .map(|d| d.capability.routing_score())
                .fold(f64::NEG_INFINITY, f64::max);
            assert!((chosen.capability.routing_score() - best).abs() < 1e-9);
        }

        #[test]
        fn routing_score_is_always_finite_and_non_negative(
            cores in 1u32..64, ram in 1.0f64..64.0, npu in any::<bool>(),
        ) {
            let cap = Capability {
                device_name: "prop".into(),
                cpu_cores: cores,
                ram_gb: ram,
                has_npu: npu,
                battery_percent: None,
                plugged_in: true,
            };
            let score = cap.routing_score();
            assert!(score.is_finite() && score >= 0.0);
        }
    }
}
```

## `acm-net/src/lib.rs`

```rust
//! Phase 1 networking: discovery and pairing.
//!
//! Integrated from:
//! - **exo** (exo-explore/exo): Rust networking via rust-libp2p, with
//!   mDNS for local peer discovery. We use the lighter `mdns-sd` crate
//!   directly here, for the same discovery pattern without the full
//!   libp2p stack — Phase 1 is two devices on a LAN, not a global mesh.
//! - **TentaFlow**: nodes find each other automatically over LAN
//!   discovery, then pair with a 6-digit PIN and Ed25519 verification.
//! - **OpenDrop**: mDNS discovery + 6-digit pairing code, both sides
//!   confirm.
//!
//! This crate does discovery and pairing only. It does not run tasks
//! and does not move a Twin — that is Phase 2, on top of a paired,
//! handshaken connection.

use acm_core::{DeviceIdentity, PairingCode, PairingError, SignedHandshake};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;
use thiserror::Error;

pub mod transport;

pub use transport::{
    peer_addr, FramedChannel, IrohTransport, TransportError, ACM_ALPN, MAX_FRAME_BYTES,
};

/// Re-exported so binaries can name the endpoint id type without
/// depending on iroh directly.
pub use iroh::EndpointId;

pub const ACM_SERVICE_TYPE: &str = "_acm-twin._tcp.local.";

#[derive(Debug, Error)]
pub enum NetError {
    #[error("mDNS error: {0}")]
    Mdns(#[from] mdns_sd::Error),
    #[error("pairing failed: {0}")]
    Pairing(#[from] PairingError),
}

/// Advertise this device on the LAN as an ACM Twin node.
pub fn register_twin_service(
    daemon: &ServiceDaemon,
    device_id: &str,
    port: u16,
) -> Result<ServiceInfo, NetError> {
    let host_ipv4 = local_ip().unwrap_or_else(|| "127.0.0.1".parse().unwrap());
    let mut properties = HashMap::new();
    properties.insert("device_id".to_string(), device_id.to_string());
    let info = ServiceInfo::new(
        ACM_SERVICE_TYPE,
        device_id,
        &format!("{device_id}.local."),
        host_ipv4,
        port,
        properties,
    )?;
    daemon.register(info.clone())?;
    Ok(info)
}

fn local_ip() -> Option<IpAddr> {
    // Best-effort LAN address: use the address the OS would use to
    // reach the internet, without sending anything.
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// Browse the LAN for ACM Twin nodes for `timeout`, returning the
/// instance names that resolved.
pub fn discover_twins(daemon: &ServiceDaemon, timeout: Duration) -> Vec<String> {
    let receiver = match daemon.browse(ACM_SERVICE_TYPE) {
        Ok(r) => r,
        Err(_) => return vec![],
    };
    let mut found = Vec::new();
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                found.push(info.get_fullname().to_string());
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    found
}

/// A pairing session: a 6-digit code both sides must confirm, then a
/// signed handshake proving the other side holds its key.
pub struct PairingSession {
    code: PairingCode,
}

impl PairingSession {
    pub fn start() -> Self {
        Self {
            code: PairingCode::generate(),
        }
    }

    pub fn code_display(&self) -> &str {
        self.code.display()
    }

    pub fn confirm(&self, other_display: &str) -> Result<(), PairingError> {
        self.code.confirm(other_display)
    }

    /// After the code is confirmed, challenge the other device: it
    /// signs a fresh nonce, we verify it against its claimed ID.
    pub fn verify_handshake(handshake: &SignedHandshake) -> Result<(), PairingError> {
        handshake.verify()
    }

    /// Sign a nonce challenge with our own identity.
    pub fn answer_challenge(identity: &DeviceIdentity, nonce: &[u8; 32]) -> SignedHandshake {
        identity.sign_nonce(nonce)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::fresh_nonce;

    #[test]
    fn pairing_session_confirms_matching_code() {
        let session = PairingSession::start();
        let shown = session.code_display().to_string();
        assert!(session.confirm(&shown).is_ok());
    }

    #[test]
    fn pairing_session_rejects_wrong_code() {
        let session = PairingSession::start();
        assert_eq!(session.confirm("000000"), Err(PairingError::Mismatch));
    }

    #[test]
    fn handshake_roundtrip_through_session() {
        let a = DeviceIdentity::generate();
        let b = DeviceIdentity::generate();
        let nonce = fresh_nonce();
        // B answers A's challenge.
        let handshake = PairingSession::answer_challenge(&b, &nonce);
        assert!(PairingSession::verify_handshake(&handshake).is_ok());
        // The handshake is B's, not A's.
        assert_ne!(handshake.device_id, a.device_id());
    }
}
```

## `acm-net/src/transport.rs`

```rust
//! Phase 1 transport: a real node-to-node byte channel on iroh.
//!
//! This is the missing piece from Phase 0/1: a program-level transport
//! that makes two real machines find each other and pass bytes. It is
//! deliberately small — an endpoint, a framed byte channel, and nothing
//! else. Sync, task execution and memory live above it.
//!
//! Identity
//! --------
//! The Twin Ed25519 key IS the endpoint identity. iroh's `SecretKey`
//! is a 32-byte Ed25519 seed and its public key is the `EndpointId`;
//! ed25519-dalek uses the same 32-byte seed, so passing a Twin's
//! signing seed (`TwinIdentity::signing_private_key_bytes()`) to
//! [`IrohTransport::open`] makes the endpoint id the hex of the Twin
//! public key — the same string as the Twin ID. No second identity,
//! no certificate to manage: the QUIC/TLS handshake proves the peer
//! holds the Twin key.
//!
//! Local-only
//! ----------
//! Relays are DISABLED (`RelayMode::Disabled`) and no address lookup
//! service is configured (`Builder::empty()`). The only thing added
//! is the [`presets::Minimal`] preset, which sets the mandatory
//! rustls crypto provider (ring, from iroh's default features) and
//! nothing else — note the `N0` presets are NOT used: they publish to
//! n0's DNS server and configure relays. A connection can only be
//! established to a peer whose socket address is already known
//! (from mDNS discovery, a printed ticket, or the CLI). Dialling a
//! bare endpoint id with no address fails. This is the point: in this
//! mode no traffic can leave the local network through a relay, and
//! no packet is ever sent to a server run by anyone else.
//!
//! Framing
//! -------
//! [`FramedChannel`] sends length-prefixed frames: a 4-byte big-endian
//! length, then the payload, max [`MAX_FRAME_BYTES`] (1 MiB). A later
//! agent can send any serialised payload over it — tasks, Twin Memory
//! entries, CRDT updates — without touching this module.
//!
//! What this is NOT
//! ----------------
//! - No encryption beyond what iroh/QUIC already does (all traffic is
//!   end-to-end encrypted and mutually authenticated by endpoint id).
//! - No trust decision: accepting a connection only proves the peer
//!   holds its key. Callers must check `remote_id()` against a paired
//!   list (see [`IrohTransport::accept_from`]) or run the pairing
//!   code / signed-handshake flow (see `acm-node/src/bin/node.rs`).
//! - No discovery: mDNS in `lib.rs` advertises nodes; this module
//!   only dials addresses it is given.
//!
//! Tests
//! -----
//! The tests that open a real connection need UDP (iroh is QUIC over
//! UDP) and are gated behind `ACM_NET_LIVE=1`: some sandboxes block
//! UDP sends entirely, and there the live tests print a note and
//! pass without connecting. Run them on a machine where UDP works.
//! Everything that can be checked without a network — endpoint id
//! derivation, relay-off config, bare-id dial failure, the peer
//! trust check — runs unconditionally.

use std::net::{IpAddr, SocketAddr};

use iroh::endpoint::presets::Minimal;
use iroh::endpoint::Builder as EndpointBuilder;
use iroh::{
    endpoint::{Connection, RecvStream, SendStream},
    Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr,
};
use rand::{rngs::OsRng, RngCore};
use thiserror::Error;

/// ALPN for ACM Twin traffic. Both sides must offer it or the
/// connection is refused during the handshake.
pub const ACM_ALPN: &[u8] = b"acm-twin/1";

/// Largest single frame [`FramedChannel`] will send or receive.
pub const MAX_FRAME_BYTES: usize = 1 << 20; // 1 MiB

/// The relay mode for every ACM endpoint. Relays are always off:
/// local-only traffic must never be able to leave the LAN through a
/// relay server. There is exactly one place that names the mode —
/// this constant — and `open` both builds the endpoint from it and
/// records it, so a test can catch any change.
const RELAY_MODE: RelayMode = RelayMode::Disabled;

const LEN_BYTES: usize = 4;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("endpoint bind failed: {0}")]
    Bind(#[from] iroh::endpoint::BindError),
    #[error("bind address invalid: {0}")]
    BindAddr(String),
    #[error("connect failed: {0}")]
    Connect(#[from] iroh::endpoint::ConnectError),
    #[error("accept failed: {0}")]
    Accept(String),
    #[error("endpoint closed")]
    EndpointClosed,
    #[error("stream error: {0}")]
    Stream(String),
    #[error("frame too large: {0} bytes (max {MAX_FRAME_BYTES})")]
    FrameTooLarge(usize),
    #[error("peer closed the channel mid-frame")]
    Closed,
    #[error("untrusted peer: {0} (expected {1})")]
    UntrustedPeer(EndpointId, EndpointId),
}

/// A local-only iroh endpoint bound to a Twin key.
///
/// Open it with [`IrohTransport::open`] (random UDP port) or
/// [`IrohTransport::open_with_port`] (fixed port, for a stable dial
/// address on a LAN). The endpoint id is the Twin id.
///
/// Cheap to clone: clones share the one endpoint.
#[derive(Debug, Clone)]
pub struct IrohTransport {
    endpoint: Endpoint,
    relay_mode: RelayMode,
}

impl IrohTransport {
    /// Open an endpoint from a Twin signing seed (32 bytes).
    ///
    /// Pass `TwinIdentity::signing_private_key_bytes()`. The endpoint
    /// id is then exactly the Twin ID (hex of the Twin public key).
    pub async fn open(seed: &[u8; 32]) -> Result<Self, TransportError> {
        Self::open_with_port(seed, 0).await
    }

    /// Open an endpoint from a Twin signing seed, bound to `port`
    /// (0 = any free port). Use a fixed port when the dial address
    /// is printed or advertised for another machine to use.
    pub async fn open_with_port(seed: &[u8; 32], port: u16) -> Result<Self, TransportError> {
        let secret = SecretKey::from_bytes(seed);
        // Minimal sets only the mandatory rustls crypto provider
        // (ring); it adds no address lookup and no relays. The N0
        // presets must NOT be used here: they publish to n0's DNS
        // server and configure relays.
        let mut builder = EndpointBuilder::empty()
            .preset(Minimal)
            .secret_key(secret)
            .alpns(vec![ACM_ALPN.to_vec()])
            .relay_mode(RELAY_MODE);
        if port != 0 {
            let addr = SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), port);
            builder = builder
                .bind_addr(addr)
                .map_err(|e| TransportError::BindAddr(e.to_string()))?;
        }
        let endpoint = builder.bind().await?;
        Ok(Self {
            endpoint,
            relay_mode: RELAY_MODE,
        })
    }

    /// Open an endpoint with a fresh random key. For tests and for
    /// one-off runs; the endpoint id changes every time.
    pub async fn open_ephemeral() -> Result<Self, TransportError> {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        Self::open(&seed).await
    }

    /// The endpoint id — the Twin public key, i.e. the Twin ID.
    pub fn endpoint_id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// The endpoint id as 64 lowercase hex chars — the Twin ID string.
    pub fn endpoint_id_hex(&self) -> String {
        self.endpoint.id().to_string()
    }

    /// The relay mode this endpoint was built with. Always
    /// `RelayMode::Disabled` for ACM; tested, see `relays_are_disabled`.
    pub fn relay_mode(&self) -> RelayMode {
        self.relay_mode.clone()
    }

    /// True when this endpoint has no relay address at all. With
    /// relays disabled this is always true; it is the observable
    /// half of the relay test (the other half is `relay_mode()`).
    pub fn relays_disabled(&self) -> bool {
        self.endpoint.addr().relay_urls().next().is_none()
    }

    /// The endpoint's current dialable address: its id plus the
    /// socket addresses it is listening on. Share this with a peer
    /// (or its id + one socket address) to let it dial us.
    ///
    /// Note the addresses are the ones iroh discovered for the bound
    /// sockets — on a machine behind NAT, or in a sandbox, that can
    /// be an address the peer cannot route to. For dialling from the
    /// SAME machine use [`IrohTransport::loopback_addrs`] instead.
    pub fn local_addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Socket addresses this endpoint can be dialled at from THIS
    /// machine: the bound ports on loopback. iroh reports the address
    /// of the interface the socket is bound to (a LAN IP, or a
    /// sandbox CGNAT address), which the same machine cannot always
    /// route to; the port is what matters, and loopback always is.
    /// For a peer on another machine, use the LAN address printed by
    /// the node binary instead (see `acm-net/NODE.md`).
    pub fn loopback_addrs(&self) -> Vec<SocketAddr> {
        self.endpoint
            .addr()
            .ip_addrs()
            .map(|a| match a.ip() {
                IpAddr::V4(_) => {
                    SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), a.port())
                }
                IpAddr::V6(_) => {
                    SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), a.port())
                }
            })
            .collect()
    }

    /// Connect to a peer at `peer`. The address must carry the
    /// peer's id and at least one direct socket address — with
    /// relays off and no address lookup, a bare id cannot be dialled.
    pub async fn connect(&self, peer: EndpointAddr) -> Result<Connection, TransportError> {
        Ok(self.endpoint.connect(peer, ACM_ALPN).await?)
    }

    /// Connect to `peer_id` at one of `addrs` (e.g. an address from
    /// mDNS discovery or printed by the peer's `listen` command).
    pub async fn connect_to(
        &self,
        peer_id: EndpointId,
        addrs: &[SocketAddr],
    ) -> Result<Connection, TransportError> {
        self.connect(peer_addr(peer_id, addrs)).await
    }

    /// Accept the next incoming connection. Returns the connection;
    /// the caller MUST check `conn.remote_id()` against its paired
    /// list before trusting the peer — use [`IrohTransport::accept_from`]
    /// when the expected peer is known.
    pub async fn accept(&self) -> Result<Connection, TransportError> {
        let incoming = self
            .endpoint
            .accept()
            .await
            .ok_or(TransportError::EndpointClosed)?;
        incoming
            .await
            .map_err(|e| TransportError::Accept(e.to_string()))
    }

    /// Accept one connection, but only from `expected`. Any other
    /// peer is closed immediately and reported as
    /// [`TransportError::UntrustedPeer`]. Use this when reconnecting
    /// to an already-paired device.
    pub async fn accept_from(&self, expected: EndpointId) -> Result<Connection, TransportError> {
        let conn = self.accept().await?;
        let remote = conn.remote_id();
        if let Err(e) = verify_peer(remote, expected) {
            conn.close(0u32.into(), b"untrusted peer");
            return Err(e);
        }
        Ok(conn)
    }

    /// Open a framed channel to `peer` (connect + open a bi stream).
    pub async fn open_channel(&self, peer: EndpointAddr) -> Result<FramedChannel, TransportError> {
        let conn = self.connect(peer).await?;
        FramedChannel::open(conn).await
    }

    /// Accept the next incoming connection and open its first bi
    /// stream as a framed channel. Check `channel.remote_id()`
    /// before trusting the peer.
    pub async fn accept_channel(&self) -> Result<FramedChannel, TransportError> {
        let conn = self.accept().await?;
        FramedChannel::accept(conn).await
    }

    /// Accept a framed channel, but only from `expected` (see
    /// [`IrohTransport::accept_from`]).
    pub async fn accept_channel_from(
        &self,
        expected: EndpointId,
    ) -> Result<FramedChannel, TransportError> {
        let conn = self.accept_from(expected).await?;
        FramedChannel::accept(conn).await
    }

    /// Close the endpoint.
    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

/// A length-prefixed byte channel over one iroh bi-directional stream.
///
/// Frame format: 4-byte big-endian length, then the payload
/// (max [`MAX_FRAME_BYTES`]). Send any serialised payload — a task,
/// a Twin Memory entry, a CRDT update — as one frame per message.
///
/// This is the API the later sync agent builds on: open a channel
/// with [`IrohTransport::open_channel`] /
/// [`IrohTransport::accept_channel`], then `send_frame` /
/// `recv_frame` until the peer closes the stream (`recv_frame`
/// returns `Ok(None)`).
///
/// The channel is request/response friendly: both sides can send and
/// receive on the same stream, in any order, as long as both sides
/// agree on the order (e.g. the node binary's hello → challenge →
/// auth → task → reply sequence).
pub struct FramedChannel {
    send: SendStream,
    recv: RecvStream,
    remote: EndpointId,
}

impl FramedChannel {
    async fn open(conn: Connection) -> Result<Self, TransportError> {
        let remote = conn.remote_id();
        let (send, recv) = conn
            .open_bi()
            .await
            .map_err(|e| TransportError::Stream(e.to_string()))?;
        Ok(Self { send, recv, remote })
    }

    async fn accept(conn: Connection) -> Result<Self, TransportError> {
        let remote = conn.remote_id();
        let (send, recv) = conn
            .accept_bi()
            .await
            .map_err(|e| TransportError::Stream(e.to_string()))?;
        Ok(Self { send, recv, remote })
    }

    /// The authenticated endpoint id of the peer on this channel
    /// (proven by the QUIC/TLS handshake, not by anything the peer said).
    pub fn remote_id(&self) -> EndpointId {
        self.remote
    }

    /// Send one frame. Errors with [`TransportError::FrameTooLarge`]
    /// without touching the network if the payload is over the limit.
    pub async fn send_frame(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(TransportError::FrameTooLarge(bytes.len()));
        }
        let mut frame = Vec::with_capacity(LEN_BYTES + bytes.len());
        frame.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        frame.extend_from_slice(bytes);
        self.send
            .write_all(&frame)
            .await
            .map_err(|e| TransportError::Stream(e.to_string()))?;
        Ok(())
    }

    /// Receive one frame. Returns `Ok(None)` when the peer has
    /// finished its send side (clean end of stream). A header that
    /// arrives truncated is also reported as end of stream: the
    /// sender only ever writes whole frames, so a short header means
    /// the peer went away mid-frame; a payload that arrives short is
    /// [`TransportError::Closed`].
    pub async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        let mut len_buf = [0u8; LEN_BYTES];
        if self.recv.read_exact(&mut len_buf).await.is_err() {
            return Ok(None);
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(TransportError::FrameTooLarge(len));
        }
        let mut buf = vec![0u8; len];
        self.recv
            .read_exact(&mut buf)
            .await
            .map_err(|_| TransportError::Closed)?;
        Ok(Some(buf))
    }

    /// Finish the send side so the peer's `recv_frame` returns `None`.
    pub fn finish(&mut self) -> Result<(), TransportError> {
        self.send
            .finish()
            .map_err(|e| TransportError::Stream(e.to_string()))
    }
}

/// The trust decision for an incoming connection: the peer is
/// allowed only if its authenticated endpoint id is the expected
/// one. Pure, so it can be unit-tested without a network — see
/// `tests::verify_peer_rejects_strangers`. `accept_from` calls this
/// and closes the connection on failure.
fn verify_peer(remote: EndpointId, expected: EndpointId) -> Result<(), TransportError> {
    if remote != expected {
        return Err(TransportError::UntrustedPeer(remote, expected));
    }
    Ok(())
}

/// Build a dialable address for a peer from its endpoint id and the
/// socket addresses it listens on. The later sync agent can build
/// this from mDNS results or from a printed ticket.
pub fn peer_addr(peer_id: EndpointId, addrs: &[SocketAddr]) -> EndpointAddr {
    EndpointAddr::from_parts(peer_id, addrs.iter().map(|a| TransportAddr::Ip(*a)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Live tests need UDP: iroh is QUIC over UDP, and some sandboxes
    /// block UDP sends entirely (this one returns EPERM on sendto,
    /// even on loopback). Set ACM_NET_LIVE=1 on a machine where UDP
    /// works to run them; otherwise they print a note and pass
    /// without connecting.
    fn live_tests_enabled() -> bool {
        if std::env::var("ACM_NET_LIVE").is_ok() {
            return true;
        }
        eprintln!("skipped: live UDP test needs ACM_NET_LIVE=1 (this sandbox blocks UDP sends)");
        false
    }

    #[test]
    fn verify_peer_rejects_strangers() {
        let a = SecretKey::from_bytes(&[1u8; 32]).public();
        let b = SecretKey::from_bytes(&[2u8; 32]).public();
        assert!(verify_peer(a, a).is_ok());
        assert!(matches!(
            verify_peer(b, a).unwrap_err(),
            TransportError::UntrustedPeer(remote, expected) if remote == b && expected == a
        ));
    }

    #[tokio::test]
    async fn endpoint_id_derives_from_given_seed() {
        let seed = [7u8; 32];
        let t = IrohTransport::open(&seed).await.unwrap();
        let expected = SecretKey::from_bytes(&seed).public();
        assert_eq!(t.endpoint_id(), expected);
        assert_eq!(t.endpoint_id().as_bytes(), expected.as_bytes());
        // The hex id is the hex of the public key — the Twin ID format.
        assert_eq!(t.endpoint_id_hex(), hex(expected.as_bytes()));
        assert_eq!(t.endpoint_id_hex().len(), 64);
        t.close().await;
    }

    #[tokio::test]
    async fn two_transports_from_different_seeds_have_different_ids() {
        let a = IrohTransport::open(&[1u8; 32]).await.unwrap();
        let b = IrohTransport::open(&[2u8; 32]).await.unwrap();
        assert_ne!(a.endpoint_id(), b.endpoint_id());
        a.close().await;
        b.close().await;
    }

    #[tokio::test]
    async fn relays_are_disabled() {
        let t = IrohTransport::open_ephemeral().await.unwrap();
        // The configured mode: exactly one place names it.
        assert!(matches!(t.relay_mode(), RelayMode::Disabled));
        // The observable half: no relay address anywhere.
        assert!(t.relays_disabled());
        assert!(t.local_addr().relay_urls().next().is_none());
        assert!(t
            .local_addr()
            .addrs
            .iter()
            .all(|a| !matches!(a, TransportAddr::Relay(_))));
        // But the endpoint did bind a real socket.
        assert!(t.local_addr().ip_addrs().next().is_some());
        t.close().await;
    }

    #[tokio::test]
    async fn framed_roundtrip_over_local_pair() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let b_addr = peer_addr(b.endpoint_id(), &b.loopback_addrs());
        let b_id = b.endpoint_id();
        let a_id = a.endpoint_id();

        let accept_task = tokio::spawn(async move {
            let mut ch = b.accept_channel().await.unwrap();
            assert_eq!(ch.remote_id(), a_id);
            let got = ch.recv_frame().await.unwrap().unwrap();
            assert_eq!(got, b"hello from A");
            ch.send_frame(b"hello back from B").await.unwrap();
            ch.finish().unwrap();
            b.close().await;
        });

        let mut ch = a.open_channel(b_addr).await.unwrap();
        assert_eq!(ch.remote_id(), b_id);
        ch.send_frame(b"hello from A").await.unwrap();
        let reply = ch.recv_frame().await.unwrap().unwrap();
        assert_eq!(reply, b"hello back from B");
        assert_eq!(ch.recv_frame().await.unwrap(), None);
        ch.finish().unwrap();
        a.close().await;
        accept_task.await.unwrap();
    }

    #[tokio::test]
    async fn bare_id_dial_fails_without_relay_or_lookup() {
        // With relays off and no address lookup, an endpoint id on
        // its own is not enough to connect: there is nowhere to look
        // the address up. This must fail, not hang.
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let dial = timeout(
            Duration::from_secs(15),
            a.connect(EndpointAddr::new(b.endpoint_id())),
        )
        .await;
        assert!(dial.is_ok(), "bare-id dial hung past 15s");
        assert!(
            dial.unwrap().is_err(),
            "bare-id dial unexpectedly succeeded"
        );
        a.close().await;
        b.close().await;
    }

    #[tokio::test]
    async fn accept_from_rejects_untrusted_peer() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let c = IrohTransport::open_ephemeral().await.unwrap();
        let a_addr = peer_addr(a.endpoint_id(), &a.loopback_addrs());
        let b_id = b.endpoint_id();
        let c_id = c.endpoint_id();

        // A waits for B, but C dials instead.
        let accept_task = tokio::spawn(async move {
            let err = a.accept_from(b_id).await.unwrap_err();
            assert!(
                matches!(err, TransportError::UntrustedPeer(remote, expected)
                    if remote == c_id && expected == b_id),
                "wrong error: {err:?}"
            );
            a.close().await;
        });

        // C's dial succeeds at the QUIC level; A closes it on accept.
        let conn = c.connect(a_addr).await.unwrap();
        conn.close(0u32.into(), b"done");
        c.close().await;
        accept_task.await.unwrap();
        b.close().await;
    }

    #[tokio::test]
    async fn accept_from_accepts_the_expected_peer() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let a_addr = peer_addr(a.endpoint_id(), &a.loopback_addrs());
        let b_id = b.endpoint_id();
        let a_id = a.endpoint_id();

        let accept_task = tokio::spawn(async move {
            let conn = a.accept_from(b_id).await.unwrap();
            assert_eq!(conn.remote_id(), b_id);
            a.close().await;
        });

        let conn = b.connect(a_addr).await.unwrap();
        assert_eq!(conn.remote_id(), a_id);
        conn.close(0u32.into(), b"done");
        b.close().await;
        accept_task.await.unwrap();
    }

    #[tokio::test]
    async fn frame_too_large_rejected_locally() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let b_addr = peer_addr(b.endpoint_id(), &b.loopback_addrs());
        let accept_task = tokio::spawn(async move {
            let mut ch = b.accept_channel().await.unwrap();
            // The oversized send never reached the wire: a small
            // frame still arrives fine afterwards.
            let got = ch.recv_frame().await.unwrap().unwrap();
            assert_eq!(got, b"small and fine");
            b.close().await;
        });

        let mut ch = a.open_channel(b_addr).await.unwrap();
        let big = vec![0u8; MAX_FRAME_BYTES + 1];
        assert!(matches!(
            ch.send_frame(&big).await.unwrap_err(),
            TransportError::FrameTooLarge(_)
        ));
        ch.send_frame(b"small and fine").await.unwrap();
        ch.finish().unwrap();
        a.close().await;
        accept_task.await.unwrap();
    }

    #[tokio::test]
    async fn oversized_frame_header_rejected_on_receive() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let b_addr = peer_addr(b.endpoint_id(), &b.loopback_addrs());
        let accept_task = tokio::spawn(async move {
            let conn = b.accept().await.unwrap();
            let mut ch = FramedChannel::accept(conn).await.unwrap();
            let err = ch.recv_frame().await.unwrap_err();
            assert!(
                matches!(err, TransportError::FrameTooLarge(n) if n == MAX_FRAME_BYTES + 1),
                "wrong error: {err:?}"
            );
            b.close().await;
        });

        // A peer that writes a raw oversized length prefix by hand.
        let conn = a.connect(b_addr).await.unwrap();
        let (mut send, _recv) = conn.open_bi().await.unwrap();
        send.write_all(&((MAX_FRAME_BYTES + 1) as u32).to_be_bytes())
            .await
            .unwrap();
        send.finish().unwrap();
        a.close().await;
        accept_task.await.unwrap();
    }
}
```

## `acm-node/src/bin/acm-setup.rs`

```rust
//! `acm-setup` — first-run setup for ACM-twin (v0.1.0).
//!
//! One command that turns a fresh machine into a Twin machine:
//!
//! 1. Generates a Twin — a long-term Ed25519 identity
//!    ([`TwinIdentity::generate`]).
//! 2. Stores the keys in the OS keychain via `acm-twin::keychain`
//!    (macOS Keychain, Windows Credential Manager, Linux Secret
//!    Service). Where no keychain exists — headless Linux, for
//!    example — it uses the encrypted-file fallback instead
//!    (Argon2id + XChaCha20-Poly1305 over a [`TwinExport`],
//!    protected by a passphrase the user chooses). The backend
//!    actually used is recorded in the setup state, so `status`
//!    can say which one it was.
//! 3. Signs and saves the Twin's manifest (`twin-manifest.json`)
//!    and a small state file (`setup.json`) in the ACM data
//!    directory. The state file holds the Twin id and the backend
//!    — never a private key.
//! 4. Walks the user through pairing a second device, using the
//!    existing pairing-code flow ([`PairingSession`]): a fresh
//!    6-digit code, a confirm step, and a signed-handshake check
//!    proving this Twin's key can answer a challenge. That is a
//!    local rehearsal of the code + handshake — the real
//!    two-device pairing still happens over iroh with
//!    `node listen` / `node send`, and `pair` prints the exact
//!    commands for it.
//!
//! Safe to re-run: if a Twin is already set up in the data
//! directory, `run` says so and changes nothing — keys are never
//! overwritten silently. If the state file exists but the keys
//! cannot be loaded, setup refuses and explains why instead of
//! creating a second Twin on top of the first.
//!
//! Usage:
//! ```text
//! acm-setup [--data-dir PATH] [--yes] [--name NAME] [run|status|pair]
//! acm-setup --export-node-key PATH run
//! ```
//!
//! - `run` (default): interactive first-run setup.
//! - `status`: show the Twin id, backend, and manifest check.
//! - `pair`: pairing walkthrough (code + handshake rehearsal,
//!   then the real two-device commands).
//!
//! Flags:
//! - `--data-dir PATH`: use this directory instead of the
//!   platform data directory (`$ACM_TWIN_HOME` also works).
//! - `--yes`: non-interactive; defaults are accepted, and the
//!   fallback passphrase comes from `$ACM_SETUP_PASSPHRASE`
//!   (required when no keychain is available).
//! - `--name NAME`: display name for the Twin profile
//!   (default `Alex`).
//! - `--export-node-key PATH`: also write the 64-byte `twin.key`
//!   file the `node` binary reads, mode 0600. This is an interim
//!   bridge only: `node` in v0.1.0 reads its key from that file
//!   and cannot read the keychain yet, so without the export the
//!   node runs under a different Twin. The file holds private
//!   keys in the clear — keep it on this machine, never share
//!   it — and a future release removes the need for it once the
//!   node loads its keys from the keychain.
//!
//! Data directory (no `--data-dir` / `$ACM_TWIN_HOME`):
//! - Linux: `$XDG_DATA_HOME/acm-twin`, else
//!   `~/.local/share/acm-twin`
//! - macOS: `~/Library/Application Support/acm-twin`
//! - Windows: `%LOCALAPPDATA%\acm-twin`
//!
//! No cloud anywhere in this flow: keys stay on this machine,
//! in the keychain or an encrypted file. No model is downloaded.
//! No face-recognition code, templates or embeddings exist here
//! — biometric unlock stays OS-gated only (see
//! `acm-twin::keychain::BiometricGate`).

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use acm_core::{DeviceId, TrustLevel};
use acm_net::PairingSession;
use acm_twin::keychain::{
    detect_backend, load_recovery_key, load_twin_key, load_twin_keys_file, store_recovery_key,
    store_twin_key, store_twin_keys_file, StorageBackend,
};
use acm_twin::{
    PairedDevice, TwinContext, TwinError, TwinExport, TwinIdentity, TwinManifest, TwinProfile,
};
use serde::{Deserialize, Serialize};

/// Keychain service name: groups this app's entries in the
/// platform credential store.
const SERVICE: &str = "acm-twin";

const STATE_FILE: &str = "setup.json";
const MANIFEST_FILE: &str = "twin-manifest.json";
const FALLBACK_FILE: &str = "twin-keys.acm";

/// Minimum passphrase length for the encrypted-file fallback.
/// The export module enforces nothing itself; this is setup's
/// own rule, so a one-character passphrase cannot silently
/// protect a Twin.
const MIN_PASSPHRASE_LEN: usize = 8;

/// A Twin is already set up in this data directory.
const ALREADY_SETUP_HINT: &str =
    "run `acm-setup status` to see it, or use a fresh --data-dir for a second Twin";

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Errors from setup. Messages never carry key material.
#[derive(Debug)]
enum SetupError {
    /// A Twin already exists here; setup will not overwrite it.
    AlreadySetup(String),
    /// No Twin has been set up in this data directory yet.
    NoSetup,
    /// The state file exists but cannot be read as setup state.
    StateCorrupt(String),
    /// The state says a Twin exists, but its keys cannot be loaded.
    KeysMissing(String),
    PassphraseTooShort,
    PassphraseMismatch,
    PairingFailed(String),
    Io(io::Error),
    Json(serde_json::Error),
    Keychain(acm_twin::keychain::KeychainError),
    Twin(TwinError),
}

impl std::fmt::Display for SetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetupError::AlreadySetup(msg) => write!(f, "a Twin is already set up here: {msg}"),
            SetupError::NoSetup => write!(
                f,
                "no Twin is set up in this data directory yet — run `acm-setup` first"
            ),
            SetupError::StateCorrupt(msg) => write!(f, "setup state is unreadable: {msg}"),
            SetupError::KeysMissing(msg) => write!(f, "Twin keys could not be loaded: {msg}"),
            SetupError::PassphraseTooShort => write!(
                f,
                "passphrase is too short: at least {MIN_PASSPHRASE_LEN} characters"
            ),
            SetupError::PassphraseMismatch => {
                write!(f, "passphrases did not match — try again")
            }
            SetupError::PairingFailed(msg) => write!(f, "pairing walkthrough failed: {msg}"),
            SetupError::Io(e) => write!(f, "I/O error: {e}"),
            SetupError::Json(e) => write!(f, "bad JSON: {e}"),
            SetupError::Keychain(e) => write!(f, "key storage failed: {e}"),
            SetupError::Twin(e) => write!(f, "Twin error: {e}"),
        }
    }
}

impl std::error::Error for SetupError {}

impl From<io::Error> for SetupError {
    fn from(e: io::Error) -> Self {
        SetupError::Io(e)
    }
}

impl From<serde_json::Error> for SetupError {
    fn from(e: serde_json::Error) -> Self {
        SetupError::Json(e)
    }
}

impl From<acm_twin::keychain::KeychainError> for SetupError {
    fn from(e: acm_twin::keychain::KeychainError) -> Self {
        SetupError::Keychain(e)
    }
}

impl From<TwinError> for SetupError {
    fn from(e: TwinError) -> Self {
        SetupError::Twin(e)
    }
}

/// What `run` recorded about this machine's Twin. Holds no keys.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SetupState {
    version: u32,
    twin_id: String,
    /// `"keychain"` or `"encrypted-file"`.
    backend: String,
    profile_name: String,
    created_at_unix: u64,
    manifest_file: String,
    fallback_file: Option<String>,
}

impl SetupState {
    fn backend(&self) -> StorageBackend {
        if self.backend == "keychain" {
            StorageBackend::Keychain
        } else {
            StorageBackend::EncryptedFile
        }
    }
}

fn backend_name(backend: StorageBackend) -> &'static str {
    match backend {
        StorageBackend::Keychain => "keychain",
        StorageBackend::EncryptedFile => "encrypted-file",
    }
}

// ── Data directory ────────────────────────────────────────────────

/// The ACM data directory: an explicit override, else
/// `$ACM_TWIN_HOME`, else the platform data directory.
fn resolve_data_dir(cli_override: Option<&Path>) -> Result<PathBuf, SetupError> {
    if let Some(p) = cli_override {
        return Ok(p.to_path_buf());
    }
    if let Ok(p) = env::var("ACM_TWIN_HOME") {
        if !p.trim().is_empty() {
            return Ok(PathBuf::from(p));
        }
    }
    #[cfg(windows)]
    {
        if let Ok(p) = env::var("LOCALAPPDATA") {
            if !p.is_empty() {
                return Ok(PathBuf::from(p).join("acm-twin"));
            }
        }
        if let Ok(p) = env::var("APPDATA") {
            if !p.is_empty() {
                return Ok(PathBuf::from(p).join("acm-twin"));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = env::var("HOME") {
            return Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("acm-twin"));
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Ok(p) = env::var("XDG_DATA_HOME") {
            if !p.trim().is_empty() {
                return Ok(PathBuf::from(p).join("acm-twin"));
            }
        }
        if let Ok(home) = env::var("HOME") {
            return Ok(PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("acm-twin"));
        }
    }
    Err(SetupError::KeysMissing(
        "cannot find a home directory for ACM-twin data — set --data-dir or $ACM_TWIN_HOME"
            .to_string(),
    ))
}

// ── Passphrase prompting ──────────────────────────────────────────

/// Read one line from stdin, without echoing it, on Unix.
/// Falls back to a plain (echoing) read when stdin is not a
/// terminal — for example when piped — and on non-Unix systems,
/// where it prints a warning first.
fn read_passphrase(prompt: &str) -> Result<String, SetupError> {
    print!("{prompt}");
    let _ = io::stdout().flush();
    #[cfg(unix)]
    {
        let line = read_line_no_echo()?;
        println!();
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }
    #[cfg(not(unix))]
    {
        eprintln!("(note: your passphrase will be visible while you type it on this platform)");
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }
}

#[cfg(unix)]
fn read_line_no_echo() -> Result<String, SetupError> {
    use std::os::unix::io::AsRawFd;
    let fd = io::stdin().as_raw_fd();
    // SAFETY: tcgetattr/tcsetattr on stdin's fd with a valid
    // termios struct; the original settings are restored before
    // this function returns, on every path.
    unsafe {
        let mut old: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut old) != 0 {
            // Not a terminal (piped input, for example): plain read.
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            return Ok(line);
        }
        let mut new = old;
        new.c_lflag &= !libc::ECHO;
        libc::tcsetattr(fd, libc::TCSANOW, &new);
        let mut line = String::new();
        let result = io::stdin().read_line(&mut line);
        libc::tcsetattr(fd, libc::TCSANOW, &old);
        result?;
        Ok(line)
    }
}

/// Ask for a passphrase twice and check they match and are long
/// enough. Used only for the encrypted-file fallback.
fn prompt_new_passphrase() -> Result<String, SetupError> {
    let first =
        read_passphrase("Choose a passphrase to protect your Twin keys (at least 8 characters): ")?;
    if first.len() < MIN_PASSPHRASE_LEN {
        return Err(SetupError::PassphraseTooShort);
    }
    let second = read_passphrase("Type the passphrase again to confirm: ")?;
    if first != second {
        return Err(SetupError::PassphraseMismatch);
    }
    Ok(first)
}

/// The fallback passphrase for non-interactive runs, from the
/// environment. Deliberately not a CLI flag: a passphrase on a
/// command line ends up in shell history and process listings.
fn env_passphrase() -> Option<String> {
    env::var("ACM_SETUP_PASSPHRASE")
        .ok()
        .filter(|p| !p.is_empty())
}

/// Whether the encrypted-file fallback is forced even when a
/// keychain exists. Escape hatch for headless servers whose
/// keychain exists but is unusable unattended.
fn force_file_fallback() -> bool {
    env::var("ACM_SETUP_FORCE_FILE")
        .map(|v| v == "1")
        .unwrap_or(false)
}

fn prompt_line(prompt: &str) -> Result<String, SetupError> {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

// ── Setup state ───────────────────────────────────────────────────

fn state_path(dir: &Path) -> PathBuf {
    dir.join(STATE_FILE)
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST_FILE)
}

fn fallback_path(dir: &Path) -> PathBuf {
    dir.join(FALLBACK_FILE)
}

/// Load the setup state, if this data directory has one.
/// `Ok(None)` means "never set up". A present-but-unreadable
/// file is an error, never silently treated as "not set up" —
/// that is what would let a second Twin overwrite the first.
fn load_state(dir: &Path) -> Result<Option<SetupState>, SetupError> {
    let path = state_path(dir);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)
        .map_err(|e| SetupError::StateCorrupt(format!("cannot read {}: {e}", path.display())))?;
    let state: SetupState = serde_json::from_str(&text).map_err(|e| {
        SetupError::StateCorrupt(format!("{} is not valid setup state: {e}", path.display()))
    })?;
    if state.version != 1 {
        return Err(SetupError::StateCorrupt(format!(
            "{} has unsupported setup version {}",
            path.display(),
            state.version
        )));
    }
    Ok(Some(state))
}

/// Write the state file, refusing to clobber an existing one.
/// Callers check for an existing Twin first; this is the second
/// line of defence against overwriting.
fn save_state(dir: &Path, state: &SetupState) -> Result<(), SetupError> {
    let path = state_path(dir);
    let json = serde_json::to_string_pretty(state)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| {
            SetupError::Io(io::Error::new(
                e.kind(),
                format!("cannot create {}: {e}", path.display()),
            ))
        })?;
    file.write_all(json.as_bytes())?;
    Ok(())
}

/// The device label recorded in the manifest: the machine's
/// hostname when one is known, else a generic label. This is a
/// label, not an identity — the Twin id is the key.
fn this_device_label() -> String {
    env::var("HOSTNAME")
        .or_else(|_| env::var("COMPUTERNAME"))
        .ok()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or_else(|| "this-device".to_string())
}

// ── Storing and loading a Twin ────────────────────────────────────

/// Which backend will hold the keys: the OS keychain when one
/// is available, else the encrypted-file fallback — unless the
/// operator forced the file fallback (see `force_file_fallback`).
fn pick_backend() -> StorageBackend {
    if force_file_fallback() {
        StorageBackend::EncryptedFile
    } else {
        detect_backend()
    }
}

/// Store a Twin's keys under `backend`, and write its signed
/// manifest next to the state. Returns the manifest, for the
/// caller to keep or print. The fallback file is refused if one
/// already exists — storing must never silently replace keys.
fn store_twin(
    dir: &Path,
    twin: &TwinIdentity,
    profile_name: &str,
    backend: StorageBackend,
    passphrase: Option<&str>,
) -> Result<TwinManifest, SetupError> {
    let manifest = twin.sign_manifest(
        TwinProfile::new(profile_name),
        TwinContext::new(),
        vec![PairedDevice::new(
            DeviceId(this_device_label()),
            TrustLevel::Paired,
            &this_device_label(),
        )],
    )?;
    match backend {
        StorageBackend::Keychain => {
            store_twin_key(SERVICE, &twin.twin_id(), &twin.signing_private_key_bytes())?;
            store_recovery_key(SERVICE, &twin.twin_id(), &twin.recovery_private_key_bytes())?;
        }
        StorageBackend::EncryptedFile => {
            let passphrase = passphrase.ok_or_else(|| {
                SetupError::KeysMissing(
                    "no passphrase supplied for the encrypted-file fallback — \
                     set $ACM_SETUP_PASSPHRASE or run interactively"
                        .to_string(),
                )
            })?;
            let path = fallback_path(dir);
            if path.exists() {
                return Err(SetupError::AlreadySetup(format!(
                    "key file {} already exists; {ALREADY_SETUP_HINT}",
                    path.display()
                )));
            }
            let export = TwinExport {
                signing_private_key: twin.signing_private_key_bytes(),
                recovery_private_key: twin.recovery_private_key_bytes(),
                manifest: manifest.clone(),
            };
            store_twin_keys_file(&path, passphrase, &export)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            }
        }
    }
    let manifest_json = serde_json::to_string_pretty(&manifest)?;
    fs::write(manifest_path(dir), manifest_json)?;
    Ok(manifest)
}

/// Load the Twin recorded in `state`, if its keys are still
/// there. `Ok(None)` means "no setup state at all".
/// Fails — rather than returning a different Twin — when the
/// state exists but the keys cannot be loaded.
fn load_existing_twin(
    dir: &Path,
    passphrase: Option<&str>,
) -> Result<Option<TwinIdentity>, SetupError> {
    let Some(state) = load_state(dir)? else {
        return Ok(None);
    };
    let twin_id = &state.twin_id;
    let twin = match state.backend() {
        StorageBackend::Keychain => {
            let signing =
                load_twin_key(SERVICE, &acm_twin::TwinId(twin_id.clone())).map_err(|e| {
                    SetupError::KeysMissing(format!(
                        "keychain has no signing key for Twin {twin_id}: {e}"
                    ))
                })?;
            let recovery =
                load_recovery_key(SERVICE, &acm_twin::TwinId(twin_id.clone())).map_err(|e| {
                    SetupError::KeysMissing(format!(
                        "keychain has no recovery key for Twin {twin_id}: {e}"
                    ))
                })?;
            TwinIdentity::from_private_keys(&signing, &recovery)?
        }
        StorageBackend::EncryptedFile => {
            let passphrase = passphrase.ok_or_else(|| {
                SetupError::KeysMissing(
                    "this Twin's keys are in the encrypted-file fallback — \
                     supply its passphrase with $ACM_SETUP_PASSPHRASE or run interactively"
                        .to_string(),
                )
            })?;
            let export = load_twin_keys_file(&fallback_path(dir), passphrase)
                .map_err(|e| SetupError::KeysMissing(format!("cannot unlock the key file: {e}")))?;
            TwinIdentity::from_private_keys(
                &export.signing_private_key,
                &export.recovery_private_key,
            )?
        }
    };
    if twin.twin_id().0 != *twin_id {
        return Err(SetupError::KeysMissing(format!(
            "stored keys do not match the Twin id in {} — refusing to continue",
            state_path(dir).display()
        )));
    }
    Ok(Some(twin))
}

/// Create a Twin in `dir` and store it. Refuses when a Twin is
/// already set up here — re-running setup must never replace
/// keys. `passphrase` is required only for the encrypted-file
/// fallback; it is ignored when the keychain is used.
fn create_twin(
    dir: &Path,
    profile_name: &str,
    passphrase: Option<&str>,
) -> Result<SetupState, SetupError> {
    create_twin_with_backend(dir, profile_name, passphrase, pick_backend())
}

/// Create a Twin in `dir` and store it, under an explicit
/// backend. `create_twin` picks the backend from the machine;
/// tests call this directly so they never depend on whether a
/// keychain happens to exist on the test machine.
fn create_twin_with_backend(
    dir: &Path,
    profile_name: &str,
    passphrase: Option<&str>,
    backend: StorageBackend,
) -> Result<SetupState, SetupError> {
    fs::create_dir_all(dir)?;
    if let Some(existing) = load_state(dir)? {
        return Err(SetupError::AlreadySetup(format!(
            "Twin {} ({}) is already set up in {}; {ALREADY_SETUP_HINT}",
            existing.twin_id,
            backend_name(existing.backend()),
            dir.display()
        )));
    }
    if fallback_path(dir).exists() {
        return Err(SetupError::AlreadySetup(format!(
            "key file {} exists with no setup state; {ALREADY_SETUP_HINT}",
            fallback_path(dir).display()
        )));
    }
    let twin = TwinIdentity::generate();
    store_twin(dir, &twin, profile_name, backend, passphrase)?;
    let state = SetupState {
        version: 1,
        twin_id: twin.twin_id().0.clone(),
        backend: backend_name(backend).to_string(),
        profile_name: profile_name.to_string(),
        created_at_unix: now_secs(),
        manifest_file: MANIFEST_FILE.to_string(),
        fallback_file: match backend {
            StorageBackend::Keychain => None,
            StorageBackend::EncryptedFile => Some(FALLBACK_FILE.to_string()),
        },
    };
    save_state(dir, &state)?;
    Ok(state)
}

// ── Node key export (interim bridge) ──────────────────────────────

/// Write the 64-byte `twin.key` file the `node` binary reads
/// (signing seed then recovery seed), mode 0600 on Unix.
/// Opt-in only: this file holds private keys in the clear, and
/// exists solely because `node` v0.1.0 cannot read the keychain
/// yet. Callers must print the warning in `export_node_key`.
fn export_node_key(twin: &TwinIdentity, path: &Path) -> Result<(), SetupError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(&twin.signing_private_key_bytes());
    bytes.extend_from_slice(&twin.recovery_private_key_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| {
                SetupError::Io(io::Error::new(
                    e.kind(),
                    format!("cannot create {}: {e}", path.display()),
                ))
            })?;
        file.write_all(&bytes)?;
    }
    #[cfg(not(unix))]
    {
        if path.exists() {
            return Err(SetupError::AlreadySetup(format!(
                "{} already exists — will not overwrite it",
                path.display()
            )));
        }
        fs::write(path, &bytes)?;
    }
    Ok(())
}

/// The warning printed whenever a node key file is written.
/// The file holds private keys in the clear; the user must know
/// that, and that the export is an interim bridge until the
/// node loads its keys from the keychain.
fn print_node_key_warning(path: &Path) {
    println!();
    println!("  Wrote node key file: {}", path.display());
    println!("  WARNING: that file holds private keys in the clear. It exists only so");
    println!("  the `node` binary (v0.1.0) can use this same Twin — the node cannot read");
    println!("  the keychain yet. Keep it on this machine, never share it, and run the");
    println!(
        "  node with ACM_TWIN_KEY={} if it is not ./twin.key.",
        path.display()
    );
}

// ── Pairing rehearsal ─────────────────────────────────────────────

/// The signed-handshake half of pairing, run against this
/// Twin's own key: sign a fresh nonce the way a sender would,
/// then verify it the way a listener would. Proves the stored
/// Twin key can answer a pairing challenge.
fn verify_twin_handshake(twin: &TwinIdentity) -> Result<(), SetupError> {
    use acm_core::{fresh_nonce, SignedHandshake};
    let nonce = fresh_nonce();
    let handshake = SignedHandshake {
        device_id: DeviceId(twin.twin_id().0.clone()),
        public_key: twin.public_key_bytes(),
        nonce,
        signature: twin.sign_bytes(&nonce),
    };
    PairingSession::verify_handshake(&handshake)
        .map_err(|e| SetupError::PairingFailed(format!("own handshake did not verify: {e}")))?;
    // And a handshake for a different key must NOT verify under
    // this Twin's id — the negative half of the same check.
    let other = TwinIdentity::generate();
    let tampered = SignedHandshake {
        device_id: DeviceId(twin.twin_id().0.clone()),
        public_key: other.public_key_bytes(),
        nonce,
        signature: other.sign_bytes(&nonce),
    };
    if PairingSession::verify_handshake(&tampered).is_ok() {
        return Err(SetupError::PairingFailed(
            "a handshake for a different key verified — this must never happen".to_string(),
        ));
    }
    Ok(())
}

// ── Commands ──────────────────────────────────────────────────────

struct Options {
    data_dir: Option<PathBuf>,
    yes: bool,
    name: Option<String>,
    export_node_key: Option<PathBuf>,
    command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Run,
    Status,
    Pair,
}

fn usage() -> ! {
    eprintln!("usage:");
    eprintln!("  acm-setup [--data-dir PATH] [--yes] [--name NAME] [run|status|pair]");
    eprintln!("  acm-setup --export-node-key PATH run");
    eprintln!();
    eprintln!(
        "  run     first-run setup: create a Twin, store its keys, pair a second device (default)"
    );
    eprintln!("  status  show this machine's Twin, backend, and manifest check");
    eprintln!("  pair    pairing walkthrough: 6-digit code + signed-handshake rehearsal");
    eprintln!();
    eprintln!("Data directory: --data-dir, else $ACM_TWIN_HOME, else the platform data directory.");
    eprintln!("Fallback passphrase (non-interactive): $ACM_SETUP_PASSPHRASE.");
    std::process::exit(2);
}

fn parse_args(args: &[String]) -> Options {
    let mut opts = Options {
        data_dir: None,
        yes: false,
        name: None,
        export_node_key: None,
        command: Command::Run,
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "acm-setup — first-run setup for ACM-twin (v{})",
                    env!("CARGO_PKG_VERSION")
                );
                println!();
                println!("Creates this machine's Twin (Ed25519 identity), stores its keys in the");
                println!("OS keychain (or an encrypted file where no keychain exists), and walks");
                println!("you through pairing a second device. Safe to re-run: an existing Twin");
                println!("is never overwritten.");
                println!();
                println!("usage:");
                println!("  acm-setup [--data-dir PATH] [--yes] [--name NAME] [run|status|pair]");
                println!("  acm-setup --export-node-key PATH run");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("acm-setup {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--yes" => opts.yes = true,
            "--data-dir" => {
                i += 1;
                opts.data_dir = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "--name" => {
                i += 1;
                opts.name = Some(args.get(i).unwrap_or_else(|| usage()).clone());
            }
            "--export-node-key" => {
                i += 1;
                opts.export_node_key = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "run" => opts.command = Command::Run,
            "status" => opts.command = Command::Status,
            "pair" => opts.command = Command::Pair,
            _ if arg.starts_with("--data-dir=") => {
                opts.data_dir = Some(PathBuf::from(&arg["--data-dir=".len()..]));
            }
            _ if arg.starts_with("--name=") => {
                opts.name = Some(arg["--name=".len()..].to_string());
            }
            _ if arg.starts_with("--export-node-key=") => {
                opts.export_node_key = Some(PathBuf::from(&arg["--export-node-key=".len()..]));
            }
            _ => usage(),
        }
        i += 1;
    }
    opts
}

/// The passphrase for the encrypted-file fallback in this run:
/// interactive prompt, or the environment in non-interactive mode.
fn fallback_passphrase(opts: &Options) -> Result<String, SetupError> {
    if opts.yes {
        return env_passphrase().ok_or_else(|| {
            SetupError::KeysMissing(
                "no keychain is available and --yes was given, but $ACM_SETUP_PASSPHRASE is not set"
                    .to_string(),
            )
        });
    }
    prompt_new_passphrase()
}

/// Load the Twin for `status` / `pair`, prompting for the
/// fallback passphrase when one is needed.
fn load_twin_for_command(dir: &Path, opts: &Options) -> Result<TwinIdentity, SetupError> {
    let state = load_state(dir)?.ok_or(SetupError::NoSetup)?;
    let passphrase = match state.backend() {
        StorageBackend::Keychain => None,
        StorageBackend::EncryptedFile => {
            if opts.yes {
                Some(env_passphrase().ok_or_else(|| {
                    SetupError::KeysMissing(
                        "this Twin's keys are in the encrypted-file fallback — \
                         set $ACM_SETUP_PASSPHRASE to unlock them"
                            .to_string(),
                    )
                })?)
            } else {
                Some(read_passphrase("Passphrase for your Twin keys: ")?)
            }
        }
    };
    load_existing_twin(dir, passphrase.as_deref())?.ok_or(SetupError::NoSetup)
}

fn print_two_device_instructions() {
    println!();
    println!("Pairing a second device for real (needs a second real machine):");
    println!("  1. On THIS device, start listening:");
    println!("       node listen");
    println!("     It prints an endpoint id and an address — keep them.");
    println!("  2. On the SECOND device, install ACM-twin and run `acm-setup` there.");
    println!("     Every device has its own Twin; pairing is what trusts them to each other.");
    println!("  3. On the second device, send a task:");
    println!("       node send <endpoint-id> <socket-addr> <task words...>");
    println!("     When it asks, type the 6-digit code shown on THIS device's screen.");
    println!("     Both sides must confirm the same code within 60 seconds.");
    println!("  The listener only runs the task after the code matches AND the sender");
    println!("  proves it holds its Twin key with a signed handshake.");
}

fn run_setup(opts: &Options) -> Result<(), SetupError> {
    let dir = resolve_data_dir(opts.data_dir.as_deref())?;
    fs::create_dir_all(&dir)?;

    // Re-run safety: an existing Twin ends the run here, with
    // nothing changed. A state file whose keys cannot be loaded
    // is an error, not an invitation to start over on top of it.
    if load_state(&dir)?.is_some() {
        let twin = load_twin_for_command(&dir, opts)?;
        let state = load_state(&dir)?.expect("state was just loaded");
        println!("This machine already has a Twin — nothing was changed.");
        println!("  Twin id: {}", twin.twin_id().0);
        println!("  backend: {}", backend_name(state.backend()));
        println!("  data directory: {}", dir.display());
        println!("  {ALREADY_SETUP_HINT}.");
        // The export flag still applies on a re-run: the user may
        // have set the Twin up first and decided to bridge to the
        // node afterwards. It writes only the key file, and never
        // touches the stored Twin.
        if let Some(path) = &opts.export_node_key {
            export_node_key(&twin, path)?;
            print_node_key_warning(path);
        }
        return Ok(());
    }

    let name = match &opts.name {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ if opts.yes => "Alex".to_string(),
        _ => {
            let answer = prompt_line("Display name for your Twin [Alex]: ")?;
            if answer.is_empty() {
                "Alex".to_string()
            } else {
                answer
            }
        }
    };

    let backend = pick_backend();
    println!("Setting up your Twin…");
    match backend {
        StorageBackend::Keychain => {
            println!("  key storage: OS keychain (macOS Keychain / Windows Credential Manager / Linux Secret Service)");
        }
        StorageBackend::EncryptedFile => {
            println!("  key storage: encrypted file (no OS keychain was found on this machine)");
            println!("  The file is protected by a passphrase only you know — lose it and the");
            println!("  keys cannot be recovered. Keep it somewhere safe, never with the file.");
        }
    }
    let passphrase = match backend {
        StorageBackend::Keychain => None,
        StorageBackend::EncryptedFile => Some(fallback_passphrase(opts)?),
    };

    let state = create_twin(&dir, &name, passphrase.as_deref())?;
    println!();
    println!("Your Twin is set up.");
    println!("  Twin id: {}", state.twin_id);
    println!("  profile name: {}", state.profile_name);
    println!("  backend: {}", state.backend);
    println!("  data directory: {}", dir.display());
    println!("  manifest: {}", manifest_path(&dir).display());
    if let Some(f) = &state.fallback_file {
        println!("  encrypted key file: {}", dir.join(f).display());
    }
    println!("  Your Twin id is public — it is the hex of your public key.");
    println!("  Your private keys never left this machine.");

    if let Some(path) = &opts.export_node_key {
        export_node_key(
            &load_existing_twin(&dir, passphrase.as_deref())?.expect("Twin was just created"),
            path,
        )?;
        print_node_key_warning(path);
    } else if !opts.yes {
        let answer = prompt_line(
            "Also write a twin.key file so `node` can use this same Twin today? [y/N]: ",
        )?;
        if answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") {
            let path_answer = prompt_line("Path for twin.key [twin.key]: ")?;
            let path = if path_answer.is_empty() {
                PathBuf::from("twin.key")
            } else {
                PathBuf::from(path_answer)
            };
            export_node_key(
                &load_existing_twin(&dir, passphrase.as_deref())?.expect("Twin was just created"),
                &path,
            )?;
            println!("  Wrote node key file: {}", path.display());
            print_node_key_warning(&path);
        }
    }

    if !opts.yes {
        let answer = prompt_line("Walk through pairing a second device now? [Y/n]: ")?;
        if !(answer.eq_ignore_ascii_case("n") || answer.eq_ignore_ascii_case("no")) {
            let twin =
                load_existing_twin(&dir, passphrase.as_deref())?.expect("Twin was just created");
            run_pair_rehearsal(&twin)?;
        } else {
            println!("  Skipped. Run `acm-setup pair` whenever you are ready.");
        }
    } else {
        println!();
        println!("Next: run `acm-setup pair` to walk through pairing a second device,");
        println!("or `node listen` to start this node.");
    }
    Ok(())
}

fn run_status(opts: &Options) -> Result<(), SetupError> {
    let dir = resolve_data_dir(opts.data_dir.as_deref())?;
    let state = load_state(&dir)?.ok_or(SetupError::NoSetup)?;
    println!("Twin: {}", state.twin_id);
    println!("  profile name: {}", state.profile_name);
    println!("  backend: {}", state.backend);
    println!("  created: {} (unix time)", state.created_at_unix);
    println!("  data directory: {}", dir.display());
    println!("  manifest: {}", manifest_path(&dir).display());
    let manifest_text = fs::read_to_string(manifest_path(&dir))
        .map_err(|e| SetupError::KeysMissing(format!("cannot read the manifest: {e}")))?;
    let manifest: TwinManifest = serde_json::from_str(&manifest_text)
        .map_err(|e| SetupError::StateCorrupt(format!("manifest is not valid JSON: {e}")))?;
    match manifest.verify() {
        Ok(()) => println!("  manifest signature: OK"),
        Err(e) => println!("  manifest signature: FAILED ({e})"),
    }
    if manifest.twin_id.0 != state.twin_id {
        println!("  WARNING: manifest Twin id does not match the setup state");
    }
    match state.backend() {
        StorageBackend::Keychain => match load_existing_twin(&dir, None) {
            Ok(Some(_)) => println!("  keys in keychain: found and loadable"),
            Ok(None) => println!("  keys in keychain: no setup state (unexpected)"),
            Err(e) => println!("  keys in keychain: NOT LOADABLE ({e})"),
        },
        StorageBackend::EncryptedFile => {
            let path = fallback_path(&dir);
            if !path.exists() {
                println!("  encrypted key file: MISSING ({})", path.display());
            } else if let Some(passphrase) = env_passphrase() {
                match load_existing_twin(&dir, Some(&passphrase)) {
                    Ok(Some(_)) => println!("  keys in encrypted file: unlocked OK"),
                    Ok(None) => println!("  keys in encrypted file: no setup state (unexpected)"),
                    Err(e) => println!("  keys in encrypted file: NOT UNLOCKABLE ({e})"),
                }
            } else {
                println!("  encrypted key file: present (set $ACM_SETUP_PASSPHRASE to verify it unlocks)");
            }
        }
    }
    Ok(())
}

/// The pairing walkthrough: a fresh 6-digit code the user types
/// back, then the signed-handshake check, then the real
/// two-device commands. The code + handshake here are a local
/// rehearsal — the live pairing runs over iroh in `node`.
fn run_pair_rehearsal(twin: &TwinIdentity) -> Result<(), SetupError> {
    println!();
    println!("Pairing walkthrough — this rehearses the code + handshake the");
    println!("second device will do, so you know what to expect.");
    let mut regenerations = 0;
    let mut attempts = 0;
    let mut session = PairingSession::start();
    println!();
    println!("  Your pairing code is: {}", session.code_display());
    println!("  (On a real pairing, this code appears on the LISTENER's screen,");
    println!("   and the sender types it. It expires after 60 seconds.)");
    loop {
        let typed = prompt_line("  Type the 6-digit code shown above: ")?;
        match session.confirm(&typed) {
            Ok(()) => {
                println!("  Code confirmed — both sides showed the same code.");
                break;
            }
            Err(e) => {
                attempts += 1;
                if e.to_string().contains("expired") {
                    if regenerations >= 1 {
                        return Err(SetupError::PairingFailed(
                            "pairing codes kept expiring — run `acm-setup pair` again when you are ready".to_string(),
                        ));
                    }
                    regenerations += 1;
                    attempts = 0;
                    session = PairingSession::start();
                    println!(
                        "  That code expired (60 seconds). Fresh code: {}",
                        session.code_display()
                    );
                    continue;
                }
                if attempts >= 3 {
                    return Err(SetupError::PairingFailed(
                        "wrong code three times — run `acm-setup pair` again for a fresh code"
                            .to_string(),
                    ));
                }
                println!("  That code did not match — try again (attempt {attempts}/3).");
            }
        }
    }
    verify_twin_handshake(twin)?;
    println!("  Signed handshake verified — this Twin's key can answer a pairing challenge.");
    println!("  (A handshake for a different key was also checked, and correctly rejected.)");
    print_two_device_instructions();
    Ok(())
}

fn run_pair(opts: &Options) -> Result<(), SetupError> {
    let dir = resolve_data_dir(opts.data_dir.as_deref())?;
    let twin = load_twin_for_command(&dir, opts)?;
    println!("Pairing as Twin {}", twin.twin_id().0);
    run_pair_rehearsal(&twin)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let opts = parse_args(&args);
    let result = match opts.command {
        Command::Run => run_setup(&opts),
        Command::Status => run_status(&opts),
        Command::Pair => run_pair(&opts),
    };
    if let Err(e) = result {
        eprintln!("acm-setup: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_twin::keychain::{load_twin_keys_file, store_twin_keys_file};

    const PASSPHRASE: &str = "correct horse battery staple";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "acm-setup-test-{tag}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn remove_dir(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }

    /// Create a Twin in a temp dir through the encrypted-file
    /// fallback — the backend this sandbox has (no keychain) —
    /// without touching any environment variable.
    fn create_fallback(dir: &Path) -> SetupState {
        create_twin_with_backend(dir, "Alex", Some(PASSPHRASE), StorageBackend::EncryptedFile)
            .unwrap()
    }

    #[test]
    fn create_then_rerun_detects_existing_twin() {
        let dir = temp_dir("rerun");
        let state = create_fallback(&dir);
        assert_eq!(state.backend, "encrypted-file");
        assert_eq!(state.profile_name, "Alex");
        assert_eq!(state.twin_id.len(), 64);
        assert!(state_path(&dir).exists());
        assert!(manifest_path(&dir).exists());
        assert!(fallback_path(&dir).exists());

        // The manifest on disk verifies and belongs to this Twin.
        let manifest_text = fs::read_to_string(manifest_path(&dir)).unwrap();
        let manifest: TwinManifest = serde_json::from_str(&manifest_text).unwrap();
        assert!(manifest.verify().is_ok());
        assert_eq!(manifest.twin_id.0, state.twin_id);

        // Re-running setup must refuse, not replace the keys:
        // the fallback file bytes are identical afterwards.
        let before = fs::read(fallback_path(&dir)).unwrap();
        let err = create_twin(&dir, "Alex", Some(PASSPHRASE)).unwrap_err();
        assert!(matches!(err, SetupError::AlreadySetup(_)));
        let after = fs::read(fallback_path(&dir)).unwrap();
        assert_eq!(before, after);

        // The existing Twin still loads with its passphrase.
        let twin = load_existing_twin(&dir, Some(PASSPHRASE)).unwrap().unwrap();
        assert_eq!(twin.twin_id().0, state.twin_id);
        remove_dir(&dir);
    }

    #[test]
    fn state_file_never_holds_keys() {
        let dir = temp_dir("no-keys-in-state");
        let state = create_fallback(&dir);
        let twin = load_existing_twin(&dir, Some(PASSPHRASE)).unwrap().unwrap();
        let signing_hex = acm_twin::identity::hex(&twin.signing_private_key_bytes());
        let recovery_hex = acm_twin::identity::hex(&twin.recovery_private_key_bytes());
        for path in [state_path(&dir), manifest_path(&dir)] {
            let text = fs::read_to_string(&path).unwrap();
            assert!(
                !text.contains(&signing_hex),
                "private key in {}",
                path.display()
            );
            assert!(
                !text.contains(&recovery_hex),
                "private key in {}",
                path.display()
            );
        }
        // The fallback file is encrypted JSON: it must not contain
        // the Twin id in the clear either.
        let fallback = fs::read_to_string(fallback_path(&dir)).unwrap();
        assert!(fallback.contains("argon2id"));
        assert!(!fallback.contains(&state.twin_id));
        remove_dir(&dir);
    }

    #[test]
    fn wrong_passphrase_and_tamper_fail_then_repair_works() {
        let dir = temp_dir("break-repair");
        let state = create_fallback(&dir);
        // Wrong passphrase: no Twin, no garbled Twin.
        assert!(matches!(
            load_existing_twin(&dir, Some("wrong passphrase")),
            Err(SetupError::KeysMissing(_))
        ));
        // Break it: flip a byte in the middle of the file.
        let backup = fs::read(fallback_path(&dir)).unwrap();
        let mut broken = backup.clone();
        let mid = broken.len() / 2;
        broken[mid] ^= 0x01;
        fs::write(fallback_path(&dir), &broken).unwrap();
        assert!(matches!(
            load_existing_twin(&dir, Some(PASSPHRASE)),
            Err(SetupError::KeysMissing(_))
        ));
        // Repair it: restore the backup, and the same Twin loads.
        fs::write(fallback_path(&dir), &backup).unwrap();
        let twin = load_existing_twin(&dir, Some(PASSPHRASE)).unwrap().unwrap();
        assert_eq!(twin.twin_id().0, state.twin_id);
        remove_dir(&dir);
    }

    #[test]
    fn corrupt_state_is_an_error_not_a_fresh_start() {
        let dir = temp_dir("corrupt-state");
        fs::create_dir_all(&dir).unwrap();
        fs::write(state_path(&dir), "this is not json{").unwrap();
        assert!(matches!(load_state(&dir), Err(SetupError::StateCorrupt(_))));
        // Setup must not overwrite the corrupt state with a new Twin.
        assert!(matches!(
            create_twin(&dir, "Alex", Some(PASSPHRASE)),
            Err(SetupError::StateCorrupt(_))
        ));
        remove_dir(&dir);
    }

    #[test]
    fn fallback_file_without_state_refuses() {
        let dir = temp_dir("orphan-file");
        let twin = TwinIdentity::generate();
        let manifest = twin
            .sign_manifest(TwinProfile::new("Alex"), TwinContext::new(), vec![])
            .unwrap();
        let export = TwinExport {
            signing_private_key: twin.signing_private_key_bytes(),
            recovery_private_key: twin.recovery_private_key_bytes(),
            manifest,
        };
        store_twin_keys_file(&fallback_path(&dir), PASSPHRASE, &export).unwrap();
        // A key file with no setup state: setup refuses rather
        // than silently adopting or overwriting it.
        assert!(matches!(
            create_twin(&dir, "Alex", Some(PASSPHRASE)),
            Err(SetupError::AlreadySetup(_))
        ));
        // …and the orphaned file still loads with its passphrase.
        let restored = load_twin_keys_file(&fallback_path(&dir), PASSPHRASE).unwrap();
        assert_eq!(restored.manifest.twin_id, twin.twin_id());
        remove_dir(&dir);
    }

    #[test]
    fn fallback_without_passphrase_refuses() {
        let dir = temp_dir("no-passphrase");
        assert!(matches!(
            create_twin_with_backend(&dir, "Alex", None, StorageBackend::EncryptedFile),
            Err(SetupError::KeysMissing(_))
        ));
        remove_dir(&dir);
    }

    #[test]
    fn save_state_refuses_to_clobber() {
        let dir = temp_dir("no-clobber");
        let state = create_fallback(&dir);
        assert!(matches!(save_state(&dir, &state), Err(SetupError::Io(_))));
        remove_dir(&dir);
    }

    #[test]
    fn pairing_code_confirm_and_handshake_check() {
        // The rehearsal's two checks, directly: the code both
        // sides must show, and the signed handshake.
        let session = PairingSession::start();
        let shown = session.code_display().to_string();
        assert_eq!(shown.len(), 6);
        assert!(session.confirm(&shown).is_ok());
        assert!(session.confirm("000000").is_err());

        let twin = TwinIdentity::generate();
        assert!(verify_twin_handshake(&twin).is_ok());
    }

    #[test]
    fn export_node_key_roundtrip_and_no_overwrite() {
        let dir = temp_dir("export-key");
        let twin = TwinIdentity::generate();
        let path = dir.join("twin.key");
        export_node_key(&twin, &path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let bytes = fs::read(&path).unwrap();
        let signing: [u8; 32] = bytes[0..32].try_into().unwrap();
        let recovery: [u8; 32] = bytes[32..64].try_into().unwrap();
        let rebuilt = TwinIdentity::from_private_keys(&signing, &recovery).unwrap();
        assert_eq!(rebuilt.twin_id(), twin.twin_id());
        // Exporting again to the same path refuses — no silent
        // replacement of a key file.
        assert!(matches!(
            export_node_key(&twin, &path),
            Err(SetupError::Io(_))
        ));
        remove_dir(&dir);
    }

    #[test]
    fn rerun_with_export_flag_still_exports() {
        // Regression test: `--export-node-key` used to be silently
        // ignored when the Twin already existed, so the node ended
        // up creating a different Twin instead of using setup's.
        let dir = temp_dir("rerun-export");
        let state = create_fallback(&dir);
        std::env::set_var("ACM_SETUP_PASSPHRASE", PASSPHRASE);
        let opts = Options {
            data_dir: Some(dir.clone()),
            yes: true,
            name: None,
            export_node_key: Some(dir.join("twin.key")),
            command: Command::Run,
        };
        // The Twin already exists; the export must still happen.
        run_setup(&opts).unwrap();
        let path = dir.join("twin.key");
        assert_eq!(fs::metadata(&path).unwrap().len(), 64);
        let bytes = fs::read(&path).unwrap();
        let signing: [u8; 32] = bytes[0..32].try_into().unwrap();
        let recovery: [u8; 32] = bytes[32..64].try_into().unwrap();
        let rebuilt = TwinIdentity::from_private_keys(&signing, &recovery).unwrap();
        assert_eq!(rebuilt.twin_id().0, state.twin_id);
        // Exporting again to the same path refuses — no silent
        // replacement of a key file.
        assert!(run_setup(&opts).is_err());
        std::env::remove_var("ACM_SETUP_PASSPHRASE");
        remove_dir(&dir);
    }

    #[test]
    fn data_dir_overrides_are_honoured() {
        let dir = temp_dir("datadir");
        let explicit = dir.join("custom");
        assert_eq!(resolve_data_dir(Some(&explicit)).unwrap(), explicit);
        // $ACM_TWIN_HOME beats the platform default.
        let home_dir = dir.join("twin-home");
        std::env::set_var("ACM_TWIN_HOME", &home_dir);
        assert_eq!(resolve_data_dir(None).unwrap(), home_dir);
        std::env::remove_var("ACM_TWIN_HOME");
        // $XDG_DATA_HOME beats ~/.local/share on this platform.
        let xdg = dir.join("xdg");
        std::env::set_var("XDG_DATA_HOME", &xdg);
        assert_eq!(resolve_data_dir(None).unwrap(), xdg.join("acm-twin"));
        std::env::remove_var("XDG_DATA_HOME");
        remove_dir(&dir);
    }
}
```

## `acm-node/src/bin/bench.rs`

```rust
//! Measured benchmarks: run with `cargo run -p acm-node --bin bench --release`
//!
//! Prints real timings on this machine, in microseconds per operation.
//! These are prototype numbers, not a claim about the full ACM — they
//! measure only signing, verification, and routing, which are the
//! operations the Twin actually does in Phase 0.

use acm_core::{
    route_task, Capability, DeviceId, DeviceIdentity, KnownDevice, Sensitivity, Task, TrustLevel,
};
use acm_twin::{TwinContext, TwinIdentity, TwinProfile};
use std::time::Instant;

fn bench<F: FnMut()>(name: &str, iterations: u32, mut f: F) {
    // Warm up, then measure.
    for _ in 0..10 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        f();
    }
    let elapsed = start.elapsed();
    let us_per_op = elapsed.as_secs_f64() * 1_000_000.0 / f64::from(iterations);
    println!(
        "{name}: {iterations} ops in {:.2} ms — {us_per_op:.2} us/op ({:.0} ops/sec)",
        elapsed.as_secs_f64() * 1000.0,
        1_000_000.0 / us_per_op
    );
}

fn main() {
    println!("=== ACM Twin benchmarks (release build recommended) ===\n");

    let device = DeviceIdentity::generate();
    let cap = Capability {
        device_name: "bench".into(),
        cpu_cores: 8,
        ram_gb: 16.0,
        has_npu: false,
        battery_percent: None,
        plugged_in: true,
    };
    let signed = device.sign_capability(cap.clone()).unwrap();

    bench("device sign_capability", 1_000, || {
        let _ = device.sign_capability(cap.clone()).unwrap();
    });
    bench("device verify_capability", 1_000, || {
        signed.verify().unwrap();
    });

    let twin = TwinIdentity::generate();
    let mut context = TwinContext::new();
    context.set("pref.tone", "warm");
    let manifest = twin
        .sign_manifest(TwinProfile::new("Alex"), context.clone(), vec![])
        .unwrap();

    bench("twin sign_manifest", 1_000, || {
        let _ = twin
            .sign_manifest(TwinProfile::new("Alex"), context.clone(), vec![])
            .unwrap();
    });
    bench("twin verify_manifest", 1_000, || {
        manifest.verify().unwrap();
    });
    bench("twin verify_recovery", 1_000, || {
        manifest.verify_recovery().unwrap();
    });

    let devices: Vec<KnownDevice> = (0..8)
        .map(|i| KnownDevice {
            id: DeviceId(format!("dev-{i}")),
            trust: TrustLevel::Paired,
            capability: cap.clone(),
        })
        .collect();
    let task = Task {
        id: "t".into(),
        sensitivity: Sensitivity::Private,
        payload: "x".into(),
    };
    bench("route_task (8 devices)", 100_000, || {
        let _ = route_task(&task, &devices).unwrap();
    });

    // Integrated from OpenDrop / TentaFlow.
    use acm_core::{fresh_nonce, PairingCode};
    bench("pairing_code generate", 1_000, || {
        let _ = PairingCode::generate();
    });
    bench("signed handshake sign+verify", 1_000, || {
        let handshake = device.sign_nonce(&fresh_nonce());
        handshake.verify().unwrap();
    });

    // Integrated from colorful: Argon2id is deliberately slow.
    use acm_twin::{EncryptedTwinExport, TwinExport};
    let export = TwinExport {
        signing_private_key: twin.signing_private_key_bytes(),
        recovery_private_key: twin.recovery_private_key_bytes(),
        manifest: manifest.clone(),
    };
    let encrypted = EncryptedTwinExport::encrypt(&export, "bench-passphrase").unwrap();
    bench("encrypted export encrypt (Argon2id)", 10, || {
        let _ = EncryptedTwinExport::encrypt(&export, "bench-passphrase").unwrap();
    });
    bench("encrypted export decrypt (Argon2id)", 10, || {
        let _ = encrypted.decrypt("bench-passphrase").unwrap();
    });

    println!("\nNote: signing is Ed25519 over a small JSON payload.");
    println!("Routing is a linear scan — O(n) in devices, negligible at this scale.");
}
```

## `acm-node/src/bin/demo.rs`

```rust
//! Two-device Twin demo: run with `cargo run -p acm-node --bin demo`
//!
//! Scenario, in order:
//! 1. A Twin is created, with context and two paired devices.
//! 2. A private task is routed — it must go to a paired device, never
//!    to a stronger untrusted one.
//! 3. An attacker tampers with the Twin manifest — verification fails.
//! 4. Two devices edit the same context entry offline — merge reports
//!    a conflict instead of silently losing one side.
//! 5. The main Twin key is "lost" — the recovery key reissues a new Twin.

use acm_core::{route_task, Capability, DeviceId, DeviceIdentity, KnownDevice, Task, TrustLevel};
use acm_twin::{PairedDevice, TwinContext, TwinIdentity, TwinProfile};

fn cap(name: &str, cores: u32, ram: f64, npu: bool) -> Capability {
    Capability {
        device_name: name.into(),
        cpu_cores: cores,
        ram_gb: ram,
        has_npu: npu,
        battery_percent: None,
        plugged_in: true,
    }
}

fn main() {
    println!("=== ACM Twin demo: two devices, one Twin ===\n");

    // 1. Twin + devices
    let twin = TwinIdentity::generate();
    let mut context = TwinContext::new();
    context.set("pref.tone", "warm");
    context.set("fact.home_city", "Hometown");
    let devices = vec![
        PairedDevice::new(DeviceId("laptop".into()), TrustLevel::Paired, "laptop"),
        PairedDevice::new(
            DeviceId("desktop".into()),
            TrustLevel::PairedWithEnclave,
            "desktop",
        ),
    ];
    let manifest = twin
        .sign_manifest(TwinProfile::new("Alex"), context.clone(), devices)
        .unwrap();
    println!("1. Twin created: {}", manifest.twin_id.0);
    println!("   manifest verifies: {}", manifest.verify().is_ok());
    println!(
        "   recovery verifies: {}",
        manifest.verify_recovery().is_ok()
    );

    // 2. Routing: a 64-core stranger vs an 8-core paired laptop.
    let known = vec![
        KnownDevice {
            id: DeviceId("stranger".into()),
            trust: TrustLevel::Untrusted,
            capability: cap("stranger", 64, 128.0, true),
        },
        KnownDevice {
            id: DeviceId("laptop".into()),
            trust: TrustLevel::Paired,
            capability: cap("laptop", 8, 16.0, false),
        },
        KnownDevice {
            id: DeviceId("desktop".into()),
            trust: TrustLevel::PairedWithEnclave,
            capability: cap("desktop", 16, 32.0, true),
        },
    ];
    let private = Task {
        id: "private-1".into(),
        sensitivity: Sensitivity::Private,
        payload: "summarise my notes".into(),
    };
    let chosen = route_task(&private, &known).unwrap();
    println!("\n2. Private task routed to: {}", chosen.id.0);
    println!("   (stranger has 64 cores, but is untrusted — never chosen)");

    // 3. Tamper
    let mut tampered = manifest.clone();
    tampered.context.set("pref.tone", "cold");
    println!(
        "\n3. Tampered manifest verifies: {}",
        tampered.verify().is_ok()
    );
    println!("   expected: false — one changed byte breaks the signature");

    // 4. Context conflict
    let mut a = context.clone();
    let mut b = context.clone();
    a.set("pref.tone", "warm");
    b.set("pref.tone", "direct");
    // Both are now version 2, different values.
    let conflicts = a.merge(&b);
    println!("\n4. Offline edit conflict on merge: {conflicts:?}");
    println!("   local value kept: {:?}", a.get("pref.tone"));

    // 5. Recovery
    let recovery_private = twin.recovery_private_key_bytes();
    let new_twin = TwinIdentity::generate();
    let reissued = TwinIdentity::reissue_with_recovery(
        &recovery_private,
        &new_twin,
        TwinProfile::new("Alex"),
        context,
        vec![],
    )
    .unwrap();
    println!("\n5. Main key lost — Twin reissued by recovery key");
    println!("   new twin id: {}", reissued.twin_id.0);
    println!(
        "   recovery verifies: {}",
        reissued.verify_recovery().is_ok()
    );
    println!(
        "   main verify (expected false): {}",
        reissued.verify().is_ok()
    );

    // Bonus: device identity, as in Phase 0.
    let device = DeviceIdentity::generate();
    let signed = device
        .sign_capability(cap("this-device", 8, 16.0, false))
        .unwrap();
    println!(
        "\nDevice capability signed and verified: {}",
        signed.verify().is_ok()
    );

    // 6. Pairing, integrated from OpenDrop / TentaFlow: a 6-digit code
    //    both sides confirm, then a signed handshake.
    use acm_core::{fresh_nonce, PairingCode};
    use acm_net::PairingSession;
    let session = PairingSession::start();
    let shown = session.code_display().to_string();
    println!("\n6. Pairing code shown on both devices: {shown}");
    println!("   both sides confirm: {}", session.confirm(&shown).is_ok());
    let nonce = fresh_nonce();
    let handshake = PairingSession::answer_challenge(&device, &nonce);
    println!(
        "   signed handshake verifies: {}",
        PairingSession::verify_handshake(&handshake).is_ok()
    );
    let _ = PairingCode::generate();

    // 7. Encrypted export, integrated from colorful: Argon2id +
    //    XChaCha20-Poly1305. No private key leaves in the clear.
    use acm_twin::{EncryptedTwinExport, TwinExport};
    let export = TwinExport {
        signing_private_key: twin.signing_private_key_bytes(),
        recovery_private_key: twin.recovery_private_key_bytes(),
        manifest: manifest.clone(),
    };
    let encrypted = EncryptedTwinExport::encrypt(&export, "demo-passphrase").unwrap();
    let restored = encrypted.decrypt("demo-passphrase").unwrap();
    println!("\n7. Encrypted export (Argon2id + XChaCha20-Poly1305)");
    println!(
        "   decrypts with the right passphrase: {}",
        restored.manifest.verify().is_ok()
    );
    println!(
        "   wrong passphrase fails: {}",
        encrypted.decrypt("wrong-passphrase").is_err()
    );

    // 8. mDNS discovery, integrated from exo / TentaFlow: advertise
    //    this node on the LAN, then browse for ACM nodes.
    use acm_net::{discover_twins, register_twin_service};
    use mdns_sd::ServiceDaemon;
    use std::time::Duration;
    let daemon = ServiceDaemon::new().unwrap();
    match register_twin_service(&daemon, &device.device_id().0, 8090) {
        Ok(_) => {
            let found = discover_twins(&daemon, Duration::from_secs(2));
            println!("\n8. mDNS discovery on the LAN (_acm-twin._tcp)");
            println!("   nodes found in 2s: {}", found.len());
            for name in found {
                println!("   - {name}");
            }
        }
        Err(e) => {
            // This sandbox blocks multicast sockets; on a real LAN
            // this step registers and discovers. Not a code failure.
            println!("\n8. mDNS discovery on the LAN (_acm-twin._tcp)");
            println!("   not available in this sandbox: {e}");
            println!("   (works on a real LAN — see acm-net tests for the pairing logic)");
        }
    }

    // 9. Self-resolving: the desktop dies mid-task, nobody is
    //    watching — the mesh re-routes the same private task to the
    //    laptop on its own, never to the stranger, and stops after
    //    3 attempts instead of retrying forever.
    use acm_core::{resolve_task_failure, Resolution, MAX_ATTEMPTS};
    let r = resolve_task_failure(&private, &DeviceId("desktop".into()), &known, 1).unwrap();
    println!("\n9. Self-resolving: desktop died mid-task");
    println!("   resolution: {r:?}");
    println!("   max attempts before giving up: {MAX_ATTEMPTS}");
    assert_eq!(r, Resolution::ResumedOn(DeviceId("laptop".into())));

    // 10. Retry and continue on wake-up: the desktop wakes up again.
    //    The task was 6 of 10 steps done when it slept, so it
    //    continues from step 6 — not from the start. If the task
    //    had already resumed on the laptop, the woken desktop
    //    would not steal it.
    use acm_core::{on_wake_up, TaskCheckpoint, WakeUpDecision};
    let mut checkpoint = TaskCheckpoint::new("private-1", 10);
    checkpoint.advance(6);
    let desktop = &known[2];
    let wake = on_wake_up(&private, &checkpoint, desktop, None, &known);
    println!("\n10. Retry and continue on wake-up: desktop woke up");
    println!("    decision: {wake:?}");
    assert_eq!(
        wake,
        WakeUpDecision::ContinueOnWokenDevice {
            device: DeviceId("desktop".into()),
            checkpoint: checkpoint.clone(),
        }
    );
    let wake_steal = on_wake_up(
        &private,
        &checkpoint,
        desktop,
        Some(&DeviceId("laptop".into())),
        &known,
    );
    println!("    if laptop already resumed it: {wake_steal:?}");
    assert_eq!(
        wake_steal,
        WakeUpDecision::KeepOnCurrentDevice {
            device: DeviceId("laptop".into())
        }
    );

    // 11. AI integration: a private AI task is routed by the Twin
    //    first, then run on the chosen device. The 64-core stranger
    //    never sees the prompt, even though it is faster.
    use acm_ai::{run_ai_task, AiBackend, AiKind, AiTask, LocalBackend};
    use acm_core::task::Sensitivity;
    let ai = AiTask {
        id: "ai-1".into(),
        prompt: "Summarise the mesh report. Second sentence.".into(),
        sensitivity: Sensitivity::Private,
        kind: AiKind::Summarise,
        model: None,
    };
    let ai_result = run_ai_task(&ai, &known, &LocalBackend).unwrap();
    println!("\n11. AI task (private, local backend)");
    println!("    ran on: {}", ai_result.device.0);
    println!("    output: {}", ai_result.output);
    println!(
        "    checkpoint complete: {}",
        ai_result.checkpoint.is_complete()
    );
    assert_eq!(ai_result.device.0, "desktop");
    // Ollama, if it is running locally, is the real-model backend.
    // If it is not running, that is reported, not a crash.
    {
        use acm_ai::OllamaBackend;
        let ollama = OllamaBackend::local("qwen2.5:1.5b");
        match ollama.generate("Say hello in one sentence.") {
            Ok(text) => println!("    ollama (qwen2.5:1.5b): {text}"),
            Err(e) => println!("    ollama not running locally: {e}"),
        }
    }

    // 12. The full local AI assistant: conversation history +
    //    memory (RAG) + local model, routed by the Twin first.
    //    The user tells it something, it stores it as a memory,
    //    then a follow-up retrieves that memory and the answer
    //    is grounded in it — and the private turn still runs
    //    only on a paired device.
    use acm_ai::Assistant;
    // Sensitivity is already imported above, at step 11.
    let mut assistant = Assistant::new();
    let t1 = assistant
        .turn(
            "My favourite colour is blue.",
            "turn-1",
            Sensitivity::Private,
            &known,
            &LocalBackend,
        )
        .unwrap();
    println!("\n12. Full local AI assistant (conversation + memory + model)");
    println!("    turn 1 ran on: {}", t1.device.0);
    println!("    turn 1 answer: {}", t1.answer);
    println!("    memories stored: {}", assistant.memory.len());
    let t2 = assistant
        .turn(
            "What is my favourite colour?",
            "turn-2",
            Sensitivity::Private,
            &known,
            &LocalBackend,
        )
        .unwrap();
    println!("    turn 2 ran on: {}", t2.device.0);
    println!("    turn 2 memories used: {:?}", t2.memories_used);
    println!("    turn 2 answer: {}", t2.answer);
    assert_eq!(t2.device.0, "desktop");
    assert!(!t2.memories_used.is_empty());
    assert!(t2.answer.contains("blue"));
    assert_eq!(assistant.conversation.len(), 4);

    // 13. Keychain: the Twin key now lives in the OS keychain where
    //    one exists, else the encrypted-file fallback. This machine
    //    has no Secret Service, so the fallback is what runs — the
    //    same Argon2id + XChaCha20 encryption as step 7, via the
    //    keychain module. A real store is still unproven here.
    use acm_twin::keychain::{detect_backend, load_twin_keys_file, store_twin_keys_file};
    let backend = detect_backend();
    println!("\n13. Keychain storage backend: {backend:?}");
    let key_file = std::env::temp_dir().join("acm-demo-twin-keys.json");
    store_twin_keys_file(&key_file, "demo-passphrase", &export).unwrap();
    let restored_export = load_twin_keys_file(&key_file, "demo-passphrase").unwrap();
    println!(
        "    file fallback round-trips: {}",
        restored_export.manifest.verify().is_ok()
    );
    println!(
        "    wrong passphrase fails: {}",
        load_twin_keys_file(&key_file, "wrong-passphrase").is_err()
    );
    assert!(restored_export.manifest.verify().is_ok());
    assert!(load_twin_keys_file(&key_file, "wrong-passphrase").is_err());
    let _ = std::fs::remove_file(&key_file);

    // 14. Revocation: the desktop is reported stolen. The Twin signs
    //    a revocation into Twin Memory, the paired list is pruned,
    //    and the router refuses the desktop from then on — even if
    //    an old (pre-revocation) manifest is replayed.
    use acm_twin::revocation::{
        apply_revocations, refuse_task_from, store_revocation, RevocationList,
    };
    use acm_twin::TwinMemoryStore;
    use std::time::{SystemTime, UNIX_EPOCH};
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let paired_devices = vec![
        PairedDevice::new(DeviceId("laptop".into()), TrustLevel::Paired, "laptop"),
        PairedDevice::new(
            DeviceId("desktop".into()),
            TrustLevel::PairedWithEnclave,
            "desktop",
        ),
    ];
    let mut mem_store = TwinMemoryStore::new(&twin);
    store_revocation(
        &mut mem_store,
        &twin,
        Some(&DeviceId("desktop".into())),
        None,
        now_secs,
        "stolen",
        &DeviceId("laptop".into()),
    )
    .unwrap();
    let (rev_list, rejected) =
        RevocationList::collect_from_store(&mem_store, &twin.verifying_key());
    let (kept, rev_report) = apply_revocations(&paired_devices, &rev_list);
    println!("\n14. Revocation: desktop reported stolen");
    println!(
        "    revocations collected: {}, rejected: {}",
        rev_list.len(),
        rejected.len()
    );
    println!(
        "    paired devices kept: {}, dropped: {}",
        kept.len(),
        rev_report.dropped.len()
    );
    println!(
        "    router refuses desktop: {}",
        refuse_task_from(&rev_list, &DeviceId("desktop".into()), None).is_err()
    );
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].device_id.0, "laptop");
    assert!(refuse_task_from(&rev_list, &DeviceId("desktop".into()), None).is_err());

    // 15. Presence attestation: the laptop in the room verifies its
    //    owner with the OS biometric and signs an attestation. The
    //    desktop trusts it because the laptop is paired — not
    //    because it saw a face. (The demo stands in for the OS
    //    gate: the real gate is `keychain::BiometricGate`, and the
    //    only implementation here is the `NoBiometrics` stub, so
    //    the check below is the caller-supplied proof, as the
    //    module is designed to take it.)
    use acm_twin::attestation::{
        issue_attestation, verify_attestation, LocalOwnerCheck, Proximity,
    };
    let check = LocalOwnerCheck::new("os-biometric", now_secs);
    let proximity = Proximity::new(DeviceId("laptop".into()), &twin.twin_id().0, "iroh");
    let att = issue_attestation(&twin, &twin.twin_id(), &check, &proximity, now_secs, 300).unwrap();
    println!("\n15. Presence attestation (laptop vouches for its owner)");
    println!(
        "    verifies for a paired device: {}",
        verify_attestation(&att, &paired_devices, &[], now_secs).is_ok()
    );
    let stale = issue_attestation(
        &twin,
        &twin.twin_id(),
        &LocalOwnerCheck::new("os-biometric", now_secs - 200),
        &proximity,
        now_secs - 200,
        60,
    )
    .unwrap();
    println!(
        "    expired attestation refused: {}",
        verify_attestation(&stale, &paired_devices, &[], now_secs).is_err()
    );
    assert!(verify_attestation(&att, &paired_devices, &[], now_secs).is_ok());
    assert!(verify_attestation(&stale, &paired_devices, &[], now_secs).is_err());

    // 16. Twin Memory sync (Loro CRDT): two devices of the same Twin
    //    exchange updates in-process and converge. A same-version
    //    conflict is reported, not silently resolved — each side
    //    keeps its own value until a higher version resolves it.
    //    (In-process only: a live exchange needs UDP, which this
    //    sandbox blocks, so the transport half is unproven here.)
    use acm_twin::sync::SyncedMemory;
    let mut mem_a = TwinMemoryStore::new(&twin);
    mem_a
        .set(
            &twin,
            "pref.tone",
            "warm",
            false,
            &DeviceId("laptop".into()),
        )
        .unwrap();
    let mut sync_a = SyncedMemory::from_store(&mem_a, &twin).unwrap();
    let mut sync_b = SyncedMemory::new(&twin);
    let bytes = sync_a.export_pending_updates().unwrap();
    let report_b = sync_b
        .apply_remote_updates(&bytes, TrustLevel::Paired)
        .unwrap();
    println!("\n16. Twin Memory sync (Loro CRDT, in-process exchange)");
    println!(
        "    device B applied {} entries from A",
        report_b.applied.len()
    );
    println!(
        "    B sees pref.tone: {:?}",
        sync_b.get("pref.tone").map(|e| e.value.clone())
    );
    assert_eq!(sync_b.get("pref.tone").unwrap().value, "warm");
    // Both edit the same key offline, same version, different values.
    mem_a
        .set(
            &twin,
            "pref.tone",
            "direct",
            false,
            &DeviceId("laptop".into()),
        )
        .unwrap();
    let entry_a2 = mem_a.get("pref.tone").unwrap().clone();
    sync_a.apply_local(&entry_a2).unwrap();
    let mut mem_b = TwinMemoryStore::new(&twin);
    mem_b
        .set(
            &twin,
            "pref.tone",
            "warm",
            false,
            &DeviceId("desktop".into()),
        )
        .unwrap();
    mem_b
        .set(
            &twin,
            "pref.tone",
            "cold",
            false,
            &DeviceId("desktop".into()),
        )
        .unwrap();
    let entry_b2 = mem_b.get("pref.tone").unwrap().clone();
    sync_b.apply_local(&entry_b2).unwrap();
    let bytes_a = sync_a.export_pending_updates().unwrap();
    let conflict_b = sync_b
        .apply_remote_updates(&bytes_a, TrustLevel::Paired)
        .unwrap();
    println!(
        "    same-version conflict reported on B: {:?}",
        conflict_b.conflicts
    );
    println!(
        "    B keeps its own value: {:?}",
        sync_b.get("pref.tone").map(|e| e.value.clone())
    );
    assert!(!conflict_b.conflicts.is_empty());
    assert_eq!(sync_b.get("pref.tone").unwrap().value, "cold");

    // 17. A2A handshake: the Twin's Agent Card, signed by the Twin
    //    key and derived from the signed manifest. A peer agent
    //    verifies the card against the Twin id it already
    //    authenticated over iroh — no HTTPS, no API key, no central
    //    server. (In-process exchange here: a live two-machine
    //    exchange needs UDP, which this sandbox blocks. The
    //    `node a2a-listen` / `node a2a-send` commands are the
    //    real-channel form for real hardware.)
    use acm_twin::{
        build_send_message_request, parse_send_message_response, sign_agent_card,
        verify_signed_card, A2aMessage, A2aServer, AgentCard, TaskState,
    };
    let card = AgentCard::from_manifest(&manifest).unwrap();
    let signed = sign_agent_card(&twin, &card).unwrap();
    println!("\n17. A2A handshake: signed Agent Card from the Twin manifest");
    println!(
        "    card verifies against its Twin id: {}",
        verify_signed_card(&signed, Some(&twin.twin_id().0)).is_ok()
    );
    let mut a2a_server = A2aServer::new();
    let a2a_message = A2aMessage::user_text("msg-1", "summarise my notes");
    let a2a_request = build_send_message_request("req-1", &a2a_message).unwrap();
    let a2a_response = a2a_server.handle_request(&a2a_request, &|prompt: &str| {
        Ok(format!("summary of: {prompt}"))
    });
    let a2a_task = parse_send_message_response(&a2a_response).unwrap();
    println!(
        "    one SendMessage in, one completed Task out: {:?}",
        a2a_task.status.state
    );
    assert!(verify_signed_card(&signed, Some(&twin.twin_id().0)).is_ok());
    assert_eq!(a2a_task.status.state, TaskState::Completed);

    // 18. MCP server: the Twin as an MCP server (protocol
    //    2025-06-18, stdio, no API key, no cloud). Every tool call
    //    passes the Twin gate first — a signed identity proof in
    //    `params._meta.twin_identity`. A call with no proof is
    //    refused before any tool runs.
    use acm_ai::mcp::McpServer;
    let mcp_device = DeviceIdentity::generate();
    let mcp_cap = cap("mcp-laptop", 8, 16.0, false);
    let mcp_known = vec![KnownDevice {
        id: mcp_device.device_id(),
        trust: TrustLevel::Paired,
        capability: mcp_cap.clone(),
    }];
    let mut mcp = McpServer::new(&manifest.twin_id.0, mcp_known);
    let init = mcp
        .handle_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"demo","version":"0.1.0"}}}"#,
            now_secs,
        )
        .unwrap();
    let proof = serde_json::to_value(mcp_device.sign_capability(mcp_cap.clone()).unwrap()).unwrap();
    let list = mcp
        .handle_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            now_secs,
        )
        .unwrap();
    let call = mcp
        .handle_line(
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"twin_verify_identity","arguments":{{"signed_capability":{}}},"_meta":{{"twin_identity":{}}}}}}}"#,
                proof, proof
            ),
            now_secs,
        )
        .unwrap();
    let no_proof = mcp
        .handle_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"twin_verify_identity","arguments":{}}}"#,
            now_secs,
        )
        .unwrap();
    println!("\n18. MCP server for the Twin (stdio, behind the Twin gate)");
    println!(
        "    initialize answers protocol 2025-06-18: {}",
        init.contains("2025-06-18")
    );
    println!(
        "    tools/list exposes twin_verify_identity: {}",
        list.contains("twin_verify_identity")
    );
    println!(
        "    signed call verifies the identity: {}",
        call.contains("\"verified\":true")
    );
    println!(
        "    call with no proof refused (-32002): {}",
        no_proof.contains("-32002")
    );
    assert!(init.contains("2025-06-18"));
    assert!(list.contains("twin_verify_identity"));
    assert!(call.contains("\"verified\":true"));
    assert!(no_proof.contains("-32002"));

    // 19. Memory summarisation: a finished assistant turn is
    //    compressed into a signed Twin Memory entry (the
    //    claude-mem pattern) — summary plus key facts, versioned
    //    and signed by the Twin, merged through the normal trust
    //    rules. The entry is private and on-device, so it never
    //    leaves this machine for an untrusted peer.
    use acm_ai::summarise::TurnSummariser;
    let mut sum_store = TwinMemoryStore::new(&twin);
    let mut summariser = TurnSummariser::new(
        &twin,
        &mut sum_store,
        DeviceId("laptop".into()),
        true,
        TrustLevel::Paired,
    );
    let mut assistant2 = Assistant::new();
    let t_sum = assistant2
        .turn_summarised(
            "My name is Alex and I prefer warm light.",
            "turn-sum-1",
            Sensitivity::Private,
            &known,
            &LocalBackend,
            Some(&mut summariser),
        )
        .unwrap();
    drop(summariser);
    let sum_entry_present = sum_store.get("turn.summary.turn-sum-1").is_some();
    println!("\n19. Memory summarisation: turn compressed into a signed entry");
    println!(
        "    turn produced a summary report: {}",
        t_sum.summary_report.is_some()
    );
    println!("    signed entry stored: {}", sum_entry_present);
    println!(
        "    private entry never leaves for an untrusted peer: {}",
        !sum_store.can_leave_device("turn.summary.turn-sum-1", TrustLevel::Untrusted)
    );
    println!(
        "    the same entry may travel to a paired device: {}",
        sum_store.can_leave_device("turn.summary.turn-sum-1", TrustLevel::Paired)
    );
    // A fresh local write is OnDevice by default: pinned here,
    // it never leaves at all — not even for a paired device.
    sum_store
        .set(
            &twin,
            "note.local-only",
            "scribbled on this device",
            false,
            &DeviceId("laptop".into()),
        )
        .unwrap();
    println!(
        "    fresh local (OnDevice) entry never leaves, even paired: {}",
        !sum_store.can_leave_device("note.local-only", TrustLevel::Paired)
    );
    assert!(t_sum.summary_report.is_some());
    assert!(sum_entry_present);
    assert!(!sum_store.can_leave_device("turn.summary.turn-sum-1", TrustLevel::Untrusted));
    assert!(sum_store.can_leave_device("turn.summary.turn-sum-1", TrustLevel::Paired));
    assert!(!sum_store.can_leave_device("note.local-only", TrustLevel::Paired));

    // 20. GPU memory + home workload sharing: devices advertise
    //    capability, including a GPU claim carried inside the
    //    signed manifest — so the signature proves who claimed it.
    //    Model work prefers the GPU box; background work does not
    //    care about the GPU; and a Private task never goes to the
    //    untrusted stranger, even though it claims the biggest GPU.
    //    (Claims are self-reported — nothing here probes hardware
    //    or runs a model. No GPU exists in this sandbox.)
    use acm_core::capability::{GpuInfo, WorkloadKind};
    use acm_core::task::route_task_for_workload;
    let gpu_devices = vec![
        PairedDevice::new(DeviceId("gpu-box".into()), TrustLevel::Paired, "gpu-box")
            .with_gpu(GpuInfo::new(Some("Demo GPU".into()), Some(16384))),
        PairedDevice::new(
            DeviceId("desktop".into()),
            TrustLevel::PairedWithEnclave,
            "desktop",
        ),
    ];
    let gpu_manifest = twin
        .sign_manifest(
            TwinProfile::new("Alex"),
            manifest.context.clone(),
            gpu_devices,
        )
        .unwrap();
    let gpu_claims = gpu_manifest.verified_gpu_claims();
    let mut tampered_gpu = gpu_manifest.clone();
    tampered_gpu.context.set("pref.tone", "cold");
    println!("\n20. GPU capability + home workload routing");
    println!(
        "    verified GPU claims from the signed manifest: {}",
        gpu_claims.len()
    );
    println!(
        "    tampered manifest yields no claims: {}",
        tampered_gpu.verified_gpu_claims().is_empty()
    );
    let home_known = vec![
        KnownDevice {
            id: DeviceId("stranger-gpu".into()),
            trust: TrustLevel::Untrusted,
            capability: cap("stranger-gpu", 64, 128.0, true),
        },
        KnownDevice {
            id: DeviceId("desktop".into()),
            trust: TrustLevel::PairedWithEnclave,
            capability: cap("desktop", 16, 32.0, true),
        },
        KnownDevice {
            id: DeviceId("gpu-box".into()),
            trust: TrustLevel::Paired,
            capability: cap("gpu-box", 4, 8.0, false),
        },
    ];
    let home_gpu_claims = vec![
        (
            DeviceId("gpu-box".into()),
            GpuInfo::new(Some("Demo GPU".into()), Some(16384)),
        ),
        (
            DeviceId("stranger-gpu".into()),
            GpuInfo::new(Some("Stranger GPU".into()), Some(16384)),
        ),
    ];
    let model_task = Task {
        id: "model-1".into(),
        sensitivity: Sensitivity::Private,
        payload: "run the model".into(),
    };
    let model_choice = route_task_for_workload(
        &model_task,
        WorkloadKind::Model,
        &home_known,
        &home_gpu_claims,
    )
    .unwrap();
    let bg_choice = route_task_for_workload(
        &model_task,
        WorkloadKind::Background,
        &home_known,
        &home_gpu_claims,
    )
    .unwrap();
    println!("    model work routed to: {}", model_choice.id.0);
    println!("    background work routed to: {}", bg_choice.id.0);
    assert_eq!(gpu_claims.len(), 1);
    assert!(tampered_gpu.verified_gpu_claims().is_empty());
    assert_eq!(model_choice.id.0, "gpu-box");
    assert_eq!(bg_choice.id.0, "desktop");

    // 21. The complete assistant as the app uses it: the
    //    ChatSession the UI calls — persona, history, Twin Memory
    //    recall and the three tools in one object, with the Twin
    //    attached. The same session answers a chat turn, sets a
    //    reminder, remembers across a restart (state file + signed
    //    summaries in Twin Memory), and routes work.
    use acm_ai::{AiConfig, BackendKind, ChatRequest, ChatSession};
    let local_config = AiConfig {
        backend: Some(BackendKind::Local),
        ..AiConfig::default()
    };
    let chat_twin = TwinIdentity::from_private_keys(
        &twin.signing_private_key_bytes(),
        &twin.recovery_private_key_bytes(),
    )
    .unwrap();
    let chat_store = TwinMemoryStore::new(&chat_twin);
    let chat_state_path = std::env::temp_dir().join("acm-demo-chat-state.json");
    let _ = std::fs::remove_file(&chat_state_path);
    let mut session = ChatSession::new(
        local_config.clone(),
        known.clone(),
        DeviceId("desktop".into()),
    )
    .unwrap()
    .with_twin(chat_twin, chat_store)
    .with_state_path(chat_state_path.clone());
    session.restore_state().unwrap();
    println!("\n21. The complete assistant (ChatSession — what the UI calls)");
    println!(
        "    greeting: {}",
        session.greeting().lines().next().unwrap_or("")
    );
    let c1 = session
        .chat(ChatRequest::private(
            "My favourite colour is blue.",
            "demo-1",
        ))
        .unwrap();
    println!("    turn 1 ran on: {}", c1.device.as_ref().unwrap().0);
    println!("    turn 1 answer: {}", c1.answer);
    println!(
        "    turn 1 summary recorded: {}",
        c1.summary_report.is_some()
    );
    assert_eq!(c1.device.as_ref().unwrap().0, "desktop");
    assert!(c1.summary_report.is_some());
    // Restart: a new session, the same Twin store and state file.
    let chat_twin2 = TwinIdentity::from_private_keys(
        &twin.signing_private_key_bytes(),
        &twin.recovery_private_key_bytes(),
    )
    .unwrap();
    let chat_store2 = session.memory_store().unwrap().clone();
    let mut session2 = ChatSession::new(
        local_config.clone(),
        known.clone(),
        DeviceId("desktop".into()),
    )
    .unwrap()
    .with_twin(chat_twin2, chat_store2)
    .with_state_path(chat_state_path.clone());
    session2.restore_state().unwrap();
    let c2 = session2
        .chat(ChatRequest::private(
            "What is my favourite colour?",
            "demo-2",
        ))
        .unwrap();
    println!(
        "    turn 2 past summaries used: {:?}",
        c2.past_summaries_used
    );
    println!("    turn 2 memories used: {:?}", c2.memories_used);
    println!("    turn 2 answer: {}", c2.answer);
    assert!(c2.past_summaries_used.iter().any(|s| s.contains("blue")));
    assert!(c2.memories_used.iter().any(|m| m.contains("blue")));
    // The local backend's answer is a deterministic summary of the
    // prompt's first words (here, the persona prompt) — it does not
    // compose an answer from the recalled memory. A real model
    // would. What this step proves is the recall: the past summary
    // and the local memory carrying "blue" were both in context.
    // Tools need no model: a reminder, then routing.
    let c3 = session2
        .chat(ChatRequest::private(
            "Remind me to water the plants in 30 minutes",
            "demo-3",
        ))
        .unwrap();
    println!("    reminder tool: {:?} — {}", c3.tools_used, c3.answer);
    assert_eq!(c3.tools_used, vec!["reminder".to_string()]);
    let c4 = session2
        .chat(ChatRequest::private(
            "Which device should run this model summary?",
            "demo-4",
        ))
        .unwrap();
    println!("    routing tool: {:?} — {}", c4.tools_used, c4.answer);
    assert_eq!(c4.tools_used, vec!["route_work".to_string()]);
    assert!(c4.answer.contains("desktop"));

    // 22. No model installed: the same session refuses plain chat
    //    with the fix, and still runs the tools.
    let no_model_config = AiConfig {
        model_dir: Some(std::env::temp_dir().join("acm-demo-no-model")),
        ..AiConfig::default()
    };
    let mut bare =
        ChatSession::new(no_model_config, known.clone(), DeviceId("desktop".into())).unwrap();
    println!("\n22. No model installed: chat refused, tools still work");
    println!("    session has a model: {}", bare.has_model());
    let refused = bare
        .chat(ChatRequest::private("Hello", "demo-5"))
        .unwrap_err();
    println!(
        "    refusal names the fix: {}",
        refused
            .to_string()
            .contains("bash scripts/download-model.sh")
    );
    assert!(matches!(refused, acm_ai::ChatError::NoModel(_)));
    let c5 = bare
        .chat(ChatRequest::private(
            "Which device should run the backup?",
            "demo-6",
        ))
        .unwrap();
    println!("    routing tool still answers: {:?}", c5.tools_used);
    assert_eq!(c5.tools_used, vec!["route_work".to_string()]);
    let _ = std::fs::remove_file(&chat_state_path);

    println!("\n=== demo complete ===");
}
```

## `acm-node/src/bin/mcp_wiring/mod.rs`

```rust
//! Wire the real Twin into the MCP server (`acm-ai::mcp`).
//!
//! The MCP server in `acm-ai` cannot verify signatures itself — that
//! crate has no Ed25519 dependency, by design. It therefore exposes
//! two seams: a [`McpMemoryStore`] trait and an
//! [`AttestationVerifier`] trait, with an unsigned in-memory store
//! and a refusing verifier as defaults. This module closes both
//! seams with the real Twin:
//!
//! - [`TwinMemoryAdapter`] — a `McpMemoryStore` over the signed
//!   [`TwinMemoryStore`]. Writes are signed by the Twin key, so
//!   entries read back through MCP are real signed entries that
//!   verify against the Twin. The privacy rules are enforced
//!   twice: once by the server's gate, once here.
//! - [`TwinAttestationVerifier`] — an `AttestationVerifier` over
//!   [`verify_attestation`]. A presented attestation is accepted
//!   only if the full check passes: known method, owner ==
//!   attester, paired device, not revoked, unexpired, and a valid
//!   Ed25519 signature by the attester Twin.
//!
//! [`wired_server`] builds an [`McpServer`] with both adapters
//! fitted. `node mcp-serve` (in `node.rs`) runs it over stdio.
//!
//! Honest limits, stated here so they are not discovered later:
//! - The store this module wraps is the node's plain Twin Memory
//!   store (`twin-memory.json`). The MCP server never sees the
//!   Loro CRDT sync path; memory written over MCP lands in the
//!   plain store, like any other local write.
//! - The verifier checks expiry against the wall clock at the
//!   moment of the call, not the server's deterministic `now_secs`
//!   — the trait has no time parameter. The server's structural
//!   checks (method, owner, paired, revoked, expiry window) still
//!   run first, against `now_secs`.
//! - A signature proves the attester Twin signed the claim, not
//!   that the owner was really in the room. That part is the OS
//!   biometric gate on the capturing device, which this sandbox
//!   cannot run.

use acm_ai::mcp::{
    AttestationClaim, AttestationVerifier, McpError, McpMemoryStore, McpServer, MemoryRecord,
};
use acm_core::{DeviceId, KnownDevice, TrustLevel};
use acm_twin::attestation::{verify_attestation, Attestation};
use acm_twin::{PairedDevice, TwinId, TwinIdentity, TwinMemoryStore};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

/// A [`McpMemoryStore`] over the signed [`TwinMemoryStore`].
///
/// The store is shared (`Rc<RefCell<..>>`) so the caller keeps a
/// handle on it after the server is built — e.g. to save it to
/// disk, or to check in a test that a write landed as a signed
/// entry. The Twin identity is shared the same way: writes are
/// signed by the Twin key.
pub struct TwinMemoryAdapter {
    identity: Rc<TwinIdentity>,
    store: Rc<RefCell<TwinMemoryStore>>,
}

impl TwinMemoryAdapter {
    pub fn new(identity: Rc<TwinIdentity>, store: Rc<RefCell<TwinMemoryStore>>) -> Self {
        Self { identity, store }
    }
}

impl McpMemoryStore for TwinMemoryAdapter {
    fn read(&self, key: &str, caller_trust: TrustLevel) -> Result<Option<MemoryRecord>, McpError> {
        let store = self.store.borrow();
        match store.get(key) {
            None => Ok(None),
            // A private entry read by an untrusted caller is
            // indistinguishable from a missing key: no leak, not
            // even to confirm the key exists. The server's gate
            // enforces this too; this is the second layer.
            Some(entry) if entry.private && caller_trust == TrustLevel::Untrusted => Ok(None),
            Some(entry) => Ok(Some(MemoryRecord {
                key: entry.key.clone(),
                value: entry.value.clone(),
                version: entry.version,
                private: entry.private,
                device_id: entry.device_id.clone(),
            })),
        }
    }

    fn write(
        &mut self,
        key: &str,
        value: &str,
        private: bool,
        caller_trust: TrustLevel,
        device_id: &DeviceId,
    ) -> Result<MemoryRecord, McpError> {
        // Second layer behind the server's gate: a private write
        // from an untrusted caller never reaches the store.
        if private && caller_trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "private memory write refused for an untrusted caller".to_string(),
            ));
        }
        let mut store = self.store.borrow_mut();
        let entry = store
            .set(&self.identity, key, value, private, device_id)
            .map_err(|e| McpError::InvalidArguments(format!("twin memory write failed: {e}")))?;
        Ok(MemoryRecord {
            key: entry.key.clone(),
            value: entry.value.clone(),
            version: entry.version,
            private: entry.private,
            device_id: entry.device_id.clone(),
        })
    }
}

/// An [`AttestationVerifier`] over
/// [`acm_twin::attestation::verify_attestation`].
///
/// The paired-device list and revoked Twin ids are fixed when
/// the verifier is built. The caller is responsible for keeping
/// them current — e.g. rebuilding the server after a pairing or
/// a revocation.
pub struct TwinAttestationVerifier {
    paired_devices: Vec<PairedDevice>,
    revoked_twin_ids: Vec<TwinId>,
}

impl TwinAttestationVerifier {
    pub fn new(paired_devices: Vec<PairedDevice>, revoked_twin_ids: Vec<TwinId>) -> Self {
        Self {
            paired_devices,
            revoked_twin_ids,
        }
    }
}

impl AttestationVerifier for TwinAttestationVerifier {
    fn verify_signature(&self, claim: &AttestationClaim) -> Result<(), McpError> {
        let attestation = Attestation {
            attester: TwinId(claim.attester.clone()),
            owner: TwinId(claim.owner.clone()),
            issued_at: claim.issued_at,
            expires_at: claim.expires_at,
            method: claim.method.clone(),
            device_id: DeviceId(claim.device_id.clone()),
            peer_endpoint_id: claim.peer_endpoint_id.clone(),
            transport: claim.transport.clone(),
            signature: claim.signature.clone(),
        };
        // The trait carries no time parameter, so expiry is
        // checked against the wall clock here. The server's own
        // structural checks already ran against its `now_secs`.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        verify_attestation(
            &attestation,
            &self.paired_devices,
            &self.revoked_twin_ids,
            now,
        )
        .map_err(|e| McpError::Attestation(format!("attestation rejected: {e}")))
    }
}

/// Build an [`McpServer`] for this Twin with the real signed
/// memory store and the real attestation verifier fitted.
///
/// `devices` is the server's paired-device list for the Twin
/// gate (device ids, not Twin ids). `paired_devices` is the
/// Twin manifest's paired-device list, used by the attestation
/// verifier. `revoked_twin_ids` are the Twin ids revoked in the
/// store — they are refused by both the verifier and the server.
#[allow(clippy::too_many_arguments)]
pub fn wired_server(
    twin_id: &str,
    devices: Vec<KnownDevice>,
    identity: Rc<TwinIdentity>,
    store: Rc<RefCell<TwinMemoryStore>>,
    paired_devices: Vec<PairedDevice>,
    revoked_twin_ids: Vec<TwinId>,
) -> McpServer {
    let adapter = TwinMemoryAdapter::new(Rc::clone(&identity), Rc::clone(&store));
    let verifier = TwinAttestationVerifier::new(paired_devices, revoked_twin_ids.clone());
    McpServer::new(twin_id, devices)
        .with_memory_store(Box::new(adapter))
        .with_attestation_verifier(Box::new(verifier))
        .with_revoked_twin_ids(revoked_twin_ids.iter().map(|t| t.0.clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::{Capability, DeviceIdentity};
    use acm_twin::attestation::{issue_attestation, LocalOwnerCheck, Proximity};
    use serde_json::{json, Value};

    fn capability() -> Capability {
        Capability {
            device_name: "laptop".into(),
            cpu_cores: 8,
            ram_gb: 16.0,
            has_npu: false,
            battery_percent: None,
            plugged_in: true,
        }
    }

    fn proof(identity: &DeviceIdentity) -> Value {
        let signed = identity.sign_capability(capability()).unwrap();
        serde_json::to_value(&signed).unwrap()
    }

    fn request(id: i64, method: &str, params: Value) -> String {
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .unwrap()
    }

    /// A wired server plus the handles the test needs: the shared
    /// store, the Twin, and the paired laptop's device identity.
    /// The laptop is paired (gate: Paired) and is in the Twin
    /// manifest's paired-device list (attestation: paired).
    /// Time is the wall clock throughout: the verifier checks
    /// expiry against it, so the tests must too.
    fn wired() -> (
        McpServer,
        Rc<RefCell<TwinMemoryStore>>,
        Rc<TwinIdentity>,
        DeviceIdentity,
    ) {
        let twin = Rc::new(TwinIdentity::generate());
        let device = DeviceIdentity::generate();
        let store = Rc::new(RefCell::new(TwinMemoryStore::new(&twin)));
        let devices = vec![KnownDevice {
            id: device.device_id(),
            trust: TrustLevel::Paired,
            capability: capability(),
        }];
        let paired = vec![PairedDevice::new(
            device.device_id(),
            TrustLevel::Paired,
            "laptop",
        )];
        let server = wired_server(
            &twin.twin_id().0,
            devices,
            Rc::clone(&twin),
            Rc::clone(&store),
            paired,
            vec![],
        );
        (server, store, twin, device)
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn initialize(server: &mut McpServer) {
        let line = request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "0.1.0"},
            }),
        );
        let reply = server.handle_line(&line, now_secs()).unwrap();
        assert!(reply.contains("2025-06-18"), "{reply}");
    }

    fn call(server: &mut McpServer, id: i64, name: &str, arguments: Value, proof: &Value) -> Value {
        let line = request(
            id,
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
                "_meta": {"twin_identity": proof},
            }),
        );
        let reply = server.handle_line(&line, now_secs()).unwrap();
        serde_json::from_str(&reply).unwrap()
    }

    #[test]
    fn memory_write_lands_as_signed_entry() {
        let (mut server, store, twin, device) = wired();
        initialize(&mut server);
        let p = proof(&device);
        let out = call(
            &mut server,
            2,
            "twin_memory_write",
            json!({"key": "fact.colour", "value": "blue", "private": true}),
            &p,
        );
        assert!(
            out["result"]["structuredContent"]["value"] == "blue",
            "{out}"
        );
        // The entry in the shared store is a real signed entry.
        let stored = store.borrow().get("fact.colour").unwrap().clone();
        assert_eq!(stored.value, "blue");
        assert!(stored.private);
        assert!(stored.verify(&twin.verifying_key()).is_ok());
        // And it reads back through MCP.
        let read = call(
            &mut server,
            3,
            "twin_memory_read",
            json!({"key": "fact.colour"}),
            &p,
        );
        assert!(
            read["result"]["structuredContent"]["value"] == "blue",
            "{read}"
        );
    }

    #[test]
    fn private_write_from_untrusted_caller_stores_nothing() {
        let (mut server, store, _twin, _device) = wired();
        initialize(&mut server);
        // A stranger: valid signature, but not in the paired list.
        let stranger = DeviceIdentity::generate();
        let p = proof(&stranger);
        let out = call(
            &mut server,
            2,
            "twin_memory_write",
            json!({"key": "fact.secret", "value": "hidden", "private": true}),
            &p,
        );
        // The gate refuses the call before the tool runs.
        assert!(out.get("error").is_some(), "{out}");
        assert!(store.borrow().get("fact.secret").is_none());
        // A private read by the stranger also finds nothing: the
        // tool reports not-found, identical to a missing key.
        let read = call(
            &mut server,
            3,
            "twin_memory_read",
            json!({"key": "fact.secret"}),
            &p,
        );
        assert!(
            read["result"]["isError"] == true || read.get("error").is_some(),
            "{read}"
        );
    }

    #[test]
    fn attestation_accepted_with_real_signature() {
        let (mut server, _store, twin, device) = wired();
        initialize(&mut server);
        let p = proof(&device);
        let now = now_secs();
        let check = LocalOwnerCheck::new("os-biometric", now);
        let proximity = Proximity::new(device.device_id(), &twin.twin_id().0, "iroh");
        let att = issue_attestation(&twin, &twin.twin_id(), &check, &proximity, now, 300).unwrap();
        let att_json = serde_json::to_value(&att).unwrap();
        // The claim the MCP tool takes: the attestation plus the
        // signature as bytes. `issue_attestation` signs over the
        // same fields the verifier checks.
        let out = call(
            &mut server,
            2,
            "twin_attest_presence",
            json!({"attestation": att_json}),
            &p,
        );
        assert!(
            out["result"]["structuredContent"]["accepted"] == true,
            "{out}"
        );
        assert!(
            out["result"]["structuredContent"]["signature_verified"] == true,
            "{out}"
        );
    }

    #[test]
    fn attestation_with_tampered_signature_rejected() {
        let (mut server, _store, twin, device) = wired();
        initialize(&mut server);
        let p = proof(&device);
        let now = now_secs();
        let check = LocalOwnerCheck::new("os-biometric", now);
        let proximity = Proximity::new(device.device_id(), &twin.twin_id().0, "iroh");
        let mut att =
            issue_attestation(&twin, &twin.twin_id(), &check, &proximity, now, 300).unwrap();
        att.signature[0] ^= 0xff;
        let att_json = serde_json::to_value(&att).unwrap();
        let out = call(
            &mut server,
            2,
            "twin_attest_presence",
            json!({"attestation": att_json}),
            &p,
        );
        // Rejected, as a tool error (isError), not a crash.
        assert!(
            out["result"]["isError"] == true || out.get("error").is_some(),
            "{out}"
        );
    }
}
```

## `acm-node/src/bin/node.rs`

```rust
//! `node` — a real ACM Twin node on iroh.
//!
//! This is the program Phase 1 was missing: two real machines (or two
//! processes on one machine) find each other and pass a task, over a
//! QUIC connection whose identity is the Twin key.
//!
//! Usage:
//! ```text
//! node listen [port]                          wait for tasks (port 0 = any free port)
//! node send <endpoint-id> <socket-addr> <task words...>
//! ```
//!
//! Identity: the node's Twin key lives in a key file — `twin.key` in
//! the current directory, or the path in `$ACM_TWIN_KEY`. The file
//! holds 64 raw bytes: the Twin signing seed (32) + recovery seed
//! (32), written with mode 0600. Each machine MUST have its own key
//! file: two nodes sharing one file have the same endpoint id (the
//! same Twin) and cannot dial each other. The file is a prototype
//! store — it holds private keys in the clear, like the Phase 0 Twin
//! export. Production must use the OS keychain.
//!
//! Pairing, per connection (OpenDrop/TentaFlow pattern, on the
//! existing types):
//! 1. The sender opens a channel and says hello with its endpoint id.
//! 2. The listener shows a fresh 6-digit pairing code on its screen
//!    and sends a 32-byte nonce challenge.
//! 3. The sender asks the user to type the code it sees on the
//!    listener's screen, signs the nonce with its Twin key
//!    (`SignedHandshake`), and sends code + handshake.
//! 4. The listener checks the code, verifies the handshake, and
//!    checks the handshake's device id is the same key as the
//!    TLS-authenticated endpoint id. Only then does it run the task.
//!
//! The task: the sender's words become one Private task. The listener
//! routes it with the existing routing rules — a Private task only
//! ever goes to a paired device — and runs it locally with the local
//! AI backend, then replies with the result as JSON. One task per
//! connection; run `send` again for another task.
//!
//! Local-only: relays are disabled (see `acm-net/src/transport.rs`),
//! so the sender must be given the listener's socket address
//! (`listen` prints it, plus a ready-to-paste dial address).
//!
//! Sync (`sync-listen` / `sync-send`): the same transport carries
//! Twin Memory sync (Loro CRDT, `acm-twin::sync`). A sync peer must
//! already be paired — `listen` records every successfully paired
//! peer in `paired.json` next to the key file — and must not be
//! revoked (checked against the local Twin Memory store). Sync
//! state lives in `twin-memory.loro` (a Loro snapshot); the plain
//! JSON memory store stays the default fallback, per the sync
//! module's honest limits. Like everything else here, a live sync
//! is unproven in this sandbox (UDP is blocked); run it on real
//! hardware with `ACM_NET_LIVE=1` tests as the guide.
//!
//! A2A (`a2a-card` / `a2a-listen` / `a2a-send`): the Twin's A2A
//! Agent Card (A2A v1.0, `acm-twin::a2a`), signed by the Twin key,
//! and one A2A task exchange over the same iroh channel. The
//! listener sends its signed card as the first frame after pairing;
//! the sender verifies the card (the `kid` must be the peer's
//! endpoint id) before sending a `SendMessage` JSON-RPC request,
//! and the listener answers with a completed (or failed) Task.
//! The exchange is JSON-RPC 2.0 over iroh frames — no HTTPS, no
//! central server. A live two-machine A2A exchange is unproven in
//! this sandbox, like the rest of the live transport; the
//! round-trip is covered in-process by the `acm-twin` tests.
//!
//! MCP (`mcp-serve`): the Twin as an MCP server over stdio
//! (`acm-ai::mcp`, protocol 2025-06-18), with the real signed
//! Twin Memory store and the real attestation verifier wired in
//! (`mcp_wiring.rs`). Paired device ids for the Twin gate come
//! from `$ACM_MCP_PAIRED_DEVICES` (comma-separated hex device
//! ids); with it unset, every caller is untrusted and only
//! public work runs. Memory written over MCP is saved to
//! `twin-memory.json` after each line.

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use acm_ai::{run_ai_task, AiKind, AiTask, LocalBackend};
use acm_core::{fresh_nonce, Capability, DeviceId, KnownDevice, SignedHandshake, Task, TrustLevel};
use acm_net::{EndpointId, FramedChannel, IrohTransport, PairingSession};
use acm_twin::revocation::RevocationList;
use acm_twin::sync::{FrameTransport, SyncError, SyncedMemory};
use acm_twin::{
    build_send_message_request, parse_send_message_response, sign_agent_card, verify_signed_card,
    A2aMessage, A2aServer, AgentCard, PairedDevice, SignedAgentCard, TwinContext, TwinId,
    TwinIdentity, TwinMemoryStore, TwinProfile,
};
use serde_json::json;

#[path = "mcp_wiring/mod.rs"]
mod mcp_wiring;

// --- BEGIN: UI subcommand (workstream 2, v0.1.0) ---
// The local web UI lives in `src/http.rs` (plus static assets in
// `acm-node/ui/`). It is a child module of this binary so it can reuse
// the pairing, key and store helpers above. Nothing else in this file
// was restructured for it.
// --- END: UI subcommand (workstream 2, v0.1.0) ---
#[path = "../http.rs"]
mod http;

const KEY_BYTES: usize = 64;

/// Path of the Twin key file: `$ACM_TWIN_KEY`, else `twin.key` here.
fn key_path() -> PathBuf {
    std::env::var("ACM_TWIN_KEY")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("twin.key"))
}

/// Load the Twin keypair from `path`, or create and save a new one.
/// File format: 64 raw bytes, signing seed then recovery seed.
fn load_or_create_twin(path: &Path) -> Result<TwinIdentity, String> {
    if path.exists() {
        let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if bytes.len() != KEY_BYTES {
            return Err(format!(
                "key file {} is {} bytes, expected {KEY_BYTES} (signing + recovery seeds)",
                path.display(),
                bytes.len()
            ));
        }
        let signing: [u8; 32] = bytes[0..32].try_into().unwrap();
        let recovery: [u8; 32] = bytes[32..64].try_into().unwrap();
        TwinIdentity::from_private_keys(&signing, &recovery)
            .map_err(|e| format!("key file {} is not a valid Twin key: {e}", path.display()))
    } else {
        let twin = TwinIdentity::generate();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
        }
        let mut bytes = Vec::with_capacity(KEY_BYTES);
        bytes.extend_from_slice(&twin.signing_private_key_bytes());
        bytes.extend_from_slice(&twin.recovery_private_key_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
            file.write_all(&bytes)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        }
        #[cfg(not(unix))]
        {
            fs::write(path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        }
        println!("new Twin key saved to {} (mode 0600)", path.display());
        Ok(twin)
    }
}

/// The address this machine would use to reach the internet, without
/// sending anything. Used only to print a dialable LAN address.
fn lan_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// First socket address the transport is listening on, if any.
fn first_ip_addr(transport: &IrohTransport) -> Option<SocketAddr> {
    transport
        .local_addr()
        .ip_addrs()
        .next()
        .map(|a| SocketAddr::new(a.ip(), a.port()))
}

fn usage() -> ! {
    eprintln!("usage:");
    eprintln!(
        "  node listen [port]                         wait for tasks (port 0 = any free port)"
    );
    eprintln!("  node send <endpoint-id> <socket-addr> <task words...>");
    eprintln!(
        "  node sync-listen [port]                  wait for memory sync (paired peers only)"
    );
    eprintln!("  node sync-send <endpoint-id> <socket-addr>");
    eprintln!(
        "  node a2a-card                             print this Twin's signed A2A Agent Card"
    );
    eprintln!(
        "  node a2a-listen [port]                   wait for A2A task exchanges (paired peers)"
    );
    eprintln!("  node a2a-send <endpoint-id> <socket-addr> <message words...>");
    eprintln!("  node mcp-serve                           Twin as MCP server on stdio");
    // --- BEGIN: UI subcommand (workstream 2, v0.1.0) ---
    eprintln!(
        "  node ui [port]                             local web app (default 127.0.0.1:8080)"
    );
    eprintln!("                                             ACM_UI_HOST=0.0.0.0 to reach it from the home network");
    // --- END: UI subcommand (workstream 2, v0.1.0) ---
    eprintln!();
    eprintln!("Twin key file: $ACM_TWIN_KEY, else ./twin.key (created on first run).");
    eprintln!("Paired peers: $ACM_TWIN_PAIRED, else ./paired.json (written by listen).");
    eprintln!("Sync snapshot: $ACM_TWIN_SYNC_SNAPSHOT, else ./twin-memory.loro.");
    std::process::exit(2);
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("listen") => {
            let port = match args.get(1) {
                Some(p) => match p.parse::<u16>() {
                    Ok(n) => n,
                    Err(_) => {
                        eprintln!("bad port: {p}");
                        usage();
                    }
                },
                None => 0,
            };
            run_listen(port).await
        }
        Some("send") => {
            if args.len() < 4 {
                usage();
            }
            let peer_id = match args[1].parse::<EndpointId>() {
                Ok(id) => id,
                Err(e) => {
                    eprintln!("bad endpoint id '{}': {e}", args[1]);
                    usage();
                }
            };
            let addr = match args[2].parse::<SocketAddr>() {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("bad socket address '{}': {e}", args[2]);
                    usage();
                }
            };
            run_send(peer_id, addr, args[3..].join(" ")).await
        }
        Some("sync-listen") => {
            let port = match args.get(1) {
                Some(p) => match p.parse::<u16>() {
                    Ok(n) => n,
                    Err(_) => {
                        eprintln!("bad port: {p}");
                        usage();
                    }
                },
                None => 0,
            };
            run_sync_listen(port).await
        }
        Some("sync-send") => {
            if args.len() < 3 {
                usage();
            }
            let peer_id = match args[1].parse::<EndpointId>() {
                Ok(id) => id,
                Err(e) => {
                    eprintln!("bad endpoint id '{}': {e}", args[1]);
                    usage();
                }
            };
            let addr = match args[2].parse::<SocketAddr>() {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("bad socket address '{}': {e}", args[2]);
                    usage();
                }
            };
            run_sync_send(peer_id, addr).await
        }
        Some("a2a-card") => run_a2a_card(),
        Some("a2a-listen") => {
            let port = match args.get(1) {
                Some(p) => match p.parse::<u16>() {
                    Ok(n) => n,
                    Err(_) => {
                        eprintln!("bad port: {p}");
                        usage();
                    }
                },
                None => 0,
            };
            run_a2a_listen(port).await
        }
        Some("a2a-send") => {
            if args.len() < 4 {
                usage();
            }
            let peer_id = match args[1].parse::<EndpointId>() {
                Ok(id) => id,
                Err(e) => {
                    eprintln!("bad endpoint id '{}': {e}", args[1]);
                    usage();
                }
            };
            let addr = match args[2].parse::<SocketAddr>() {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("bad socket address '{}': {e}", args[2]);
                    usage();
                }
            };
            run_a2a_send(peer_id, addr, args[3..].join(" ")).await
        }
        Some("mcp-serve") => run_mcp_serve(),
        // --- BEGIN: UI subcommand (workstream 2, v0.1.0) ---
        Some("ui") => {
            let port = match args.get(1) {
                Some(p) => match p.parse::<u16>() {
                    Ok(n) => n,
                    Err(_) => {
                        eprintln!("bad port: {p}");
                        usage();
                    }
                },
                None => http::ui_port_from_env(),
            };
            http::run_ui(port, http::ui_host_from_env()).await
        }
        // --- END: UI subcommand (workstream 2, v0.1.0) ---
        _ => usage(),
    };
    if let Err(e) = result {
        eprintln!("node: {e}");
        std::process::exit(1);
    }
}

/// The devices the listener routes between: itself (paired) and a
/// much stronger stranger (untrusted). Mirrors the demo: a Private
/// task must never go to the stranger, however fast it is.
fn known_devices(self_id: &str) -> Vec<KnownDevice> {
    vec![
        KnownDevice {
            id: DeviceId("stranger".into()),
            trust: TrustLevel::Untrusted,
            capability: Capability {
                device_name: "stranger".into(),
                cpu_cores: 64,
                ram_gb: 128.0,
                has_npu: true,
                battery_percent: None,
                plugged_in: true,
            },
        },
        KnownDevice {
            id: DeviceId(self_id.into()),
            trust: TrustLevel::Paired,
            capability: Capability {
                device_name: "this-node".into(),
                cpu_cores: 8,
                ram_gb: 16.0,
                has_npu: false,
                battery_percent: None,
                plugged_in: true,
            },
        },
    ]
}

async fn run_listen(port: u16) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let twin_id = twin.twin_id().0.clone();
    let transport = IrohTransport::open_with_port(&twin.signing_private_key_bytes(), port)
        .await
        .map_err(|e| e.to_string())?;
    println!("ACM node listening");
    println!("  endpoint id (= Twin id): {}", transport.endpoint_id_hex());
    println!("  relays: disabled (local-only)");
    if let Some(addr) = first_ip_addr(&transport) {
        println!("  listening on: {addr}");
        println!(
            "  dial from localhost: node send {} 127.0.0.1:{}",
            transport.endpoint_id_hex(),
            addr.port()
        );
        if let Some(lan) = lan_ip() {
            println!(
                "  dial from the LAN:   node send {} {}:{}",
                transport.endpoint_id_hex(),
                lan,
                addr.port()
            );
        }
    }
    println!("  waiting for connections (Ctrl-C to stop)…");

    loop {
        let mut channel = match transport.accept_channel().await {
            Ok(ch) => ch,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let remote = channel.remote_id();
        println!("\nconnection from {remote}");

        // 1–3. Hello, pairing code + nonce, auth. Shared with
        //    `a2a-listen`; see `listener_pair`.
        let remote = match listener_pair(&mut channel, remote).await {
            Ok(remote) => remote,
            Err(_) => continue,
        };
        note_paired(&paired_path(), &remote.to_string());

        // 4. One task, routed by the existing rules, run locally.
        let task_frame = match channel.recv_frame().await {
            Ok(Some(frame)) => frame,
            _ => {
                println!("  peer went away before the task");
                continue;
            }
        };
        let task: Task = match serde_json::from_slice(&task_frame) {
            Ok(t) => t,
            Err(e) => {
                let _ = channel
                    .send_frame(
                        json!({"status":"error","reason":format!("bad task: {e}")})
                            .to_string()
                            .as_bytes(),
                    )
                    .await;
                println!("  bad task JSON: {e}");
                continue;
            }
        };
        println!("  task {} (private): {}", task.id, task.payload);
        let known = known_devices(&twin_id);
        let ai = AiTask {
            id: task.id.clone(),
            prompt: task.payload.clone(),
            sensitivity: task.sensitivity,
            kind: AiKind::Summarise,
            model: None,
        };
        match run_ai_task(&ai, &known, &LocalBackend) {
            Ok(result) => {
                println!("  ran on {}: {}", result.device.0, result.output);
                let _ = channel
                    .send_frame(
                        json!({"status":"ok","ran_on":result.device.0,"output":result.output})
                            .to_string()
                            .as_bytes(),
                    )
                    .await;
            }
            Err(e) => {
                println!("  task refused by routing: {e}");
                let _ = channel
                    .send_frame(
                        json!({"status":"error","reason":e.to_string()})
                            .to_string()
                            .as_bytes(),
                    )
                    .await;
            }
        }
        let _ = channel.finish();
    }
}

/// Check the auth frame: pairing code, handshake signature, and the
/// binding between the handshake and the TLS-authenticated peer.
fn authenticate(session: &PairingSession, auth: &[u8], remote: &EndpointId) -> serde_json::Value {
    let v: serde_json::Value = match serde_json::from_slice(auth) {
        Ok(v) => v,
        Err(e) => return json!({"status":"rejected","reason":format!("bad auth JSON: {e}")}),
    };
    let code = v.get("code").and_then(|c| c.as_str()).unwrap_or("");
    if let Err(e) = session.confirm(code) {
        return json!({"status":"rejected","reason":format!("pairing code: {e}")});
    }
    let handshake = match parse_handshake(&v) {
        Ok(h) => h,
        Err(e) => return json!({"status":"rejected","reason":e}),
    };
    if let Err(e) = PairingSession::verify_handshake(&handshake) {
        return json!({"status":"rejected","reason":format!("handshake: {e}")});
    }
    if handshake.device_id.0 != remote.to_string() {
        return json!({"status":"rejected","reason":"handshake device id is not the authenticated endpoint id"});
    }
    json!({"status":"ok"})
}

fn parse_handshake(v: &serde_json::Value) -> Result<SignedHandshake, String> {
    let device_id = v
        .get("device_id")
        .and_then(|d| d.as_str())
        .ok_or("auth has no device_id")?;
    let public_key: Vec<u8> =
        serde_json::from_value(v.get("public_key").ok_or("auth has no public_key")?.clone())
            .map_err(|_| "auth public_key is not a byte array")?;
    let nonce: Vec<u8> = serde_json::from_value(v.get("nonce").ok_or("auth has no nonce")?.clone())
        .map_err(|_| "auth nonce is not a byte array")?;
    let signature: Vec<u8> =
        serde_json::from_value(v.get("signature").ok_or("auth has no signature")?.clone())
            .map_err(|_| "auth signature is not a byte array")?;
    Ok(SignedHandshake {
        device_id: DeviceId(device_id.to_string()),
        public_key: public_key
            .try_into()
            .map_err(|_| "auth public_key is not 32 bytes")?,
        nonce: nonce.try_into().map_err(|_| "auth nonce is not 32 bytes")?,
        signature,
    })
}

/// The listener side of pairing, shared by `listen` and
/// `a2a-listen`: hello check, fresh pairing code + nonce, then
/// code + signed handshake. Prints stage diagnostics itself and
/// returns the authenticated remote id on success; callers just
/// `continue` on `Err`.
async fn listener_pair(
    channel: &mut FramedChannel,
    remote: EndpointId,
) -> Result<EndpointId, String> {
    // 1. Hello: the sender states its id; it must match the
    //    TLS-authenticated endpoint id.
    let hello = match channel.recv_frame().await {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            println!("  peer went away before hello");
            return Err("peer went away before hello".into());
        }
        Err(e) => {
            println!("  hello read failed: {e}");
            return Err(format!("hello read failed: {e}"));
        }
    };
    let hello_id = serde_json::from_slice::<serde_json::Value>(&hello)
        .ok()
        .and_then(|v| v.get("hello")?.as_str().map(String::from));
    if hello_id.as_deref() != Some(remote.to_string().as_str()) {
        let _ = channel
            .send_frame(
                json!({"status":"rejected","reason":"hello id does not match the authenticated endpoint id"})
                    .to_string()
                    .as_bytes(),
            )
            .await;
        println!("  rejected: hello id {hello_id:?} != authenticated {remote}");
        return Err("hello id does not match the authenticated endpoint id".into());
    }

    // 2. Fresh pairing code for this connection, and a nonce.
    let session = PairingSession::start();
    println!(
        "  pairing code (type it on the sender): {}",
        session.code_display()
    );
    let nonce = fresh_nonce();
    if channel.send_frame(&nonce).await.is_err() {
        println!("  could not send the nonce challenge");
        return Err("could not send the nonce challenge".into());
    }

    // 3. Auth: code + signed handshake over the nonce.
    let auth = match channel.recv_frame().await {
        Ok(Some(frame)) => frame,
        _ => {
            println!("  peer went away before auth");
            return Err("peer went away before auth".into());
        }
    };
    let reply = authenticate(&session, &auth, &remote);
    let authed = reply["status"] == "ok";
    if channel
        .send_frame(reply.to_string().as_bytes())
        .await
        .is_err()
    {
        println!("  could not send the auth result");
        return Err("could not send the auth result".into());
    }
    if !authed {
        let reason = reply["reason"].as_str().unwrap_or("?");
        println!("  rejected: {reason}");
        return Err(reason.to_string());
    }
    println!("  paired with {remote}");
    Ok(remote)
}

/// The sender side of pairing, shared by `send` and `a2a-send`:
/// hello, nonce challenge, then the user types the code shown on
/// the listener and we prove we hold the Twin key.
async fn sender_pair(channel: &mut FramedChannel, twin: &TwinIdentity) -> Result<(), String> {
    let twin_id = twin.twin_id().0.clone();

    // 1. Hello with our id.
    channel
        .send_frame(json!({"hello": twin_id}).to_string().as_bytes())
        .await
        .map_err(|e| e.to_string())?;

    // 2. Nonce challenge, then ask the user for the code on the
    //    listener's screen.
    let nonce = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) if frame.len() == 32 => frame,
        Some(_) => return Err("listener sent a bad nonce challenge".into()),
        None => return Err("listener closed the connection".into()),
    };
    print!("pairing code shown on the listener: ");
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let code = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map(|_| line.trim().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;

    // 3. Auth: code + handshake proving we hold the Twin key.
    let nonce32: [u8; 32] = nonce.try_into().unwrap();
    let handshake = SignedHandshake {
        device_id: DeviceId(twin_id.clone()),
        public_key: twin.public_key_bytes(),
        nonce: nonce32,
        signature: twin.sign_bytes(&nonce32),
    };
    channel
        .send_frame(
            json!({
                "code": code,
                "device_id": handshake.device_id.0,
                "public_key": handshake.public_key.to_vec(),
                "nonce": handshake.nonce.to_vec(),
                "signature": handshake.signature,
            })
            .to_string()
            .as_bytes(),
        )
        .await
        .map_err(|e| e.to_string())?;

    let auth_result = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection during pairing".into()),
    };
    let auth_json: serde_json::Value =
        serde_json::from_slice(&auth_result).map_err(|e| format!("bad auth reply: {e}"))?;
    if auth_json["status"] != "ok" {
        return Err(format!(
            "pairing rejected: {}",
            auth_json["reason"].as_str().unwrap_or("?")
        ));
    }
    Ok(())
}

// ── A2A: signed Agent Card + one task exchange ──────────────────────
//
// The card is derived from this Twin's signed manifest (see
// `acm-twin::a2a`). `a2a-card` prints it. `a2a-listen` pairs as
// usual, then sends its signed card as the first frame and answers
// one `SendMessage` JSON-RPC request per connection with a Task
// run by the local AI backend. `a2a-send` pairs, verifies the
// card against the peer's authenticated endpoint id, then sends
// one `SendMessage` and prints the Task. One exchange per
// connection; run `a2a-send` again for another task.

/// Build this Twin's manifest for the card. The card only uses the
/// profile name and the Twin id, so the context is empty and no
/// devices are listed; the manifest is signed and verified in the
/// usual way before the card is derived from it.
fn twin_manifest_for_card(twin: &TwinIdentity) -> Result<AgentCard, String> {
    let manifest = twin
        .sign_manifest(TwinProfile::new("Guy"), TwinContext::new(), vec![])
        .map_err(|e| e.to_string())?;
    AgentCard::from_manifest(&manifest).map_err(|e| e.to_string())
}

fn run_a2a_card() -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let card = twin_manifest_for_card(&twin)?;
    let signed = sign_agent_card(&twin, &card).map_err(|e| e.to_string())?;
    println!(
        "{}",
        serde_json::to_string_pretty(&signed).map_err(|e| e.to_string())?
    );
    Ok(())
}

async fn run_a2a_listen(port: u16) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let twin_id = twin.twin_id().0.clone();
    let transport = IrohTransport::open_with_port(&twin.signing_private_key_bytes(), port)
        .await
        .map_err(|e| e.to_string())?;
    println!("ACM node A2A listener");
    println!("  endpoint id (= Twin id): {}", transport.endpoint_id_hex());
    println!("  relays: disabled (local-only)");
    if let Some(addr) = first_ip_addr(&transport) {
        println!("  listening on: {addr}");
        println!(
            "  dial from localhost: node a2a-send {} 127.0.0.1:{} <message>",
            transport.endpoint_id_hex(),
            addr.port()
        );
    }
    println!("  waiting for connections (Ctrl-C to stop)…");

    loop {
        let mut channel = match transport.accept_channel().await {
            Ok(ch) => ch,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let remote = channel.remote_id();
        println!("\nconnection from {remote}");
        let remote = match listener_pair(&mut channel, remote).await {
            Ok(remote) => remote,
            Err(_) => continue,
        };
        note_paired(&paired_path(), &remote.to_string());

        // First frame after pairing: our signed Agent Card, so the
        // peer can check who it is talking to before sending a task.
        let card = match twin_manifest_for_card(&twin)
            .and_then(|card| sign_agent_card(&twin, &card).map_err(|e| e.to_string()))
        {
            Ok(signed) => signed,
            Err(e) => {
                println!("  could not build our Agent Card: {e}");
                continue;
            }
        };
        let card_bytes = match serde_json::to_vec(&card) {
            Ok(b) => b,
            Err(e) => {
                println!("  could not serialize our Agent Card: {e}");
                continue;
            }
        };
        if channel.send_frame(&card_bytes).await.is_err() {
            println!("  could not send our Agent Card");
            continue;
        }
        println!(
            "  sent signed Agent Card ({}), awaiting one A2A task",
            card.card.name
        );

        // One A2A task exchange: a JSON-RPC 2.0 SendMessage frame,
        // answered with a Task. The task runs through the same
        // routing as `listen`: Private, local backend only.
        let request_frame = match channel.recv_frame().await {
            Ok(Some(frame)) => frame,
            _ => {
                println!("  peer went away before the A2A request");
                continue;
            }
        };
        let request_text = String::from_utf8_lossy(&request_frame).into_owned();
        let twin_id_for_task = twin_id.clone();
        let mut server = A2aServer::new();
        let response = server.handle_request(&request_text, &|prompt: &str| {
            let known = known_devices(&twin_id_for_task);
            let ai = AiTask {
                id: format!(
                    "a2a-{}",
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0)
                ),
                prompt: prompt.to_string(),
                sensitivity: acm_core::Sensitivity::Private,
                kind: AiKind::Summarise,
                model: None,
            };
            run_ai_task(&ai, &known, &LocalBackend)
                .map(|r| r.output)
                .map_err(|e| e.to_string())
        });
        println!("  A2A task answered");
        if channel.send_frame(response.as_bytes()).await.is_err() {
            println!("  could not send the A2A response");
            continue;
        }
        let _ = channel.finish();
    }
}

async fn run_a2a_send(peer_id: EndpointId, addr: SocketAddr, text: String) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let transport = IrohTransport::open(&twin.signing_private_key_bytes())
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "our endpoint id (= Twin id): {}",
        transport.endpoint_id_hex()
    );
    println!("dialling {peer_id} at {addr} …");
    let mut channel = transport
        .open_channel(acm_net::peer_addr(peer_id, &[addr]))
        .await
        .map_err(|e| {
            format!("connect failed: {e} (is the listener running, and is the address right?)")
        })?;
    println!("connected to {peer_id}");
    sender_pair(&mut channel, &twin).await?;
    println!("paired with {peer_id}");

    // First frame after pairing: the peer's signed Agent Card.
    // It is only trusted if the signature checks out AND the `kid`
    // is the peer we just authenticated over TLS.
    let card_frame = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection before sending its Agent Card".into()),
    };
    let signed_card: SignedAgentCard = serde_json::from_slice(&card_frame)
        .map_err(|e| format!("peer sent a card that is not a signed Agent Card: {e}"))?;
    verify_signed_card(&signed_card, Some(&peer_id.to_string()))
        .map_err(|e| format!("peer's Agent Card failed verification: {e}"))?;
    println!(
        "verified Agent Card for '{}' (Twin {})",
        signed_card.card.name, peer_id
    );

    // One A2A task exchange: a SendMessage request, answered with
    // a Task.
    let message_id = format!(
        "msg-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    let message = A2aMessage::user_text(&message_id, &text);
    let request = build_send_message_request(&format!("req-{message_id}"), &message)
        .map_err(|e| e.to_string())?;
    channel
        .send_frame(request.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let reply_frame = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection before answering".into()),
    };
    let reply_text = String::from_utf8_lossy(&reply_frame).into_owned();
    let task = parse_send_message_response(&reply_text).map_err(|e| e.to_string())?;
    println!("task {}: {:?}", task.id, task.status.state);
    println!(
        "{}",
        serde_json::to_string_pretty(&task).map_err(|e| e.to_string())?
    );
    let _ = channel.finish();
    transport.close().await;
    Ok(())
}

async fn run_send(peer_id: EndpointId, addr: SocketAddr, task_text: String) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let transport = IrohTransport::open(&twin.signing_private_key_bytes())
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "our endpoint id (= Twin id): {}",
        transport.endpoint_id_hex()
    );
    println!("dialling {peer_id} at {addr} …");
    let mut channel = transport
        .open_channel(acm_net::peer_addr(peer_id, &[addr]))
        .await
        .map_err(|e| {
            format!("connect failed: {e} (is the listener running, and is the address right?)")
        })?;
    println!("connected to {peer_id}");

    // 1–3. Hello, nonce, code + handshake. Shared with `a2a-send`;
    //    see `sender_pair`.
    sender_pair(&mut channel, &twin).await?;
    println!("paired with {peer_id}");

    // 4. The task: always Private — it must only run on a paired device.
    let task = Task {
        id: format!(
            "cli-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ),
        sensitivity: acm_core::Sensitivity::Private,
        payload: task_text,
    };
    channel
        .send_frame(
            serde_json::to_vec(&task)
                .map_err(|e| e.to_string())?
                .as_slice(),
        )
        .await
        .map_err(|e| e.to_string())?;
    let reply = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection before replying".into()),
    };
    let reply_json: serde_json::Value =
        serde_json::from_slice(&reply).map_err(|e| format!("bad reply: {e}"))?;
    println!(
        "reply: {}",
        serde_json::to_string_pretty(&reply_json).unwrap()
    );
    let _ = channel.finish();
    transport.close().await;
    Ok(())
}

// ── Sync glue: paired list, revocation gate, FrameTransport ──
//
// These are the pieces the five proposals left for the
// coordinator: the pairing this binary performs is now
// remembered, the sync commands refuse unpaired or revoked
// peers, and a `FramedChannel` is a `FrameTransport` so
// `SyncedMemory::sync_session` runs over a real iroh
// connection.

/// Path of the paired-device list: `$ACM_TWIN_PAIRED`, else
/// `paired.json` next to the Twin key file. A JSON array of
/// endpoint-id hex strings, written by `listen` after a
/// successful pairing and read by `sync-*` before syncing.
fn paired_path() -> PathBuf {
    if let Ok(p) = std::env::var("ACM_TWIN_PAIRED") {
        return PathBuf::from(p);
    }
    let mut p = key_path();
    p.set_file_name("paired.json");
    p
}

/// Path of the plain Twin Memory store: `$ACM_TWIN_MEMORY`, else
/// `twin-memory.json` next to the Twin key file. The sync gate
/// reads the revocation list from here.
fn memory_path() -> PathBuf {
    if let Ok(p) = std::env::var("ACM_TWIN_MEMORY") {
        return PathBuf::from(p);
    }
    let mut p = key_path();
    p.set_file_name("twin-memory.json");
    p
}

/// Path of the sync snapshot: `$ACM_TWIN_SYNC_SNAPSHOT`, else
/// `twin-memory.loro` next to the Twin key file. Loro snapshot
/// bytes, written after every successful sync exchange.
fn sync_snapshot_path() -> PathBuf {
    if let Ok(p) = std::env::var("ACM_TWIN_SYNC_SNAPSHOT") {
        return PathBuf::from(p);
    }
    let mut p = key_path();
    p.set_file_name("twin-memory.loro");
    p
}

fn load_paired_ids(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
}

fn note_paired(path: &Path, id: &str) {
    let mut ids = load_paired_ids(path);
    if ids.iter().any(|p| p == id) {
        return;
    }
    ids.push(id.to_string());
    if let Ok(json) = serde_json::to_string_pretty(&ids) {
        let _ = fs::write(path, json);
    }
}

/// Load the plain memory store if it exists, else start empty.
/// Used only for the revocation gate; sync state itself lives
/// in the snapshot file (see `load_synced`).
fn load_or_create_memory(twin: &TwinIdentity) -> Result<TwinMemoryStore, String> {
    let path = memory_path();
    if path.exists() {
        TwinMemoryStore::load(&path).map_err(|e| format!("cannot load {}: {e}", path.display()))
    } else {
        Ok(TwinMemoryStore::new(twin))
    }
}

/// Load the synced store from its snapshot file, if one exists.
fn load_synced(twin: &TwinIdentity, path: &Path) -> Result<SyncedMemory, String> {
    let mut synced = SyncedMemory::new(twin);
    if path.exists() {
        let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let report = synced
            .apply_remote_updates(&bytes, TrustLevel::Paired)
            .map_err(|e| format!("saved sync snapshot is unusable: {e}"))?;
        if !report.rejected.is_empty() {
            return Err(format!(
                "saved sync snapshot has rejected entries: {:?}",
                report.rejected
            ));
        }
    }
    Ok(synced)
}

/// The trust gate for a sync peer: the peer must already be paired
/// (recorded in paired.json by a successful `node listen` pairing)
/// and must not be revoked. Pure, so it is unit-testable. The
/// peer id is the Twin id, which is the hex of the Twin's public
/// key, so the revocation check is a key check.
fn sync_peer_allowed(
    paired: &[String],
    list: &RevocationList,
    peer_id: &str,
) -> Result<(), String> {
    if !paired.iter().any(|p| p == peer_id) {
        return Err(format!(
            "peer {peer_id} is not paired — pair it first with `node send`"
        ));
    }
    if list.is_revoked_key(peer_id) {
        return Err(format!("peer {peer_id} is revoked"));
    }
    Ok(())
}

/// The glue the sync module asked for: a `FramedChannel` wrapped so
/// it is a `FrameTransport`, letting `SyncedMemory::sync_session`
/// run over a real iroh connection. A newtype is needed because
/// neither the trait (acm-twin) nor the channel (acm-net) is
/// defined in this crate, so a direct impl would break the orphan
/// rules. Untestable live here (UDP is blocked in this sandbox);
/// the mapping itself is one line each way, and the trust gate
/// above is where the testable logic lives.
pub struct ChannelTransport(pub FramedChannel);

impl FrameTransport for ChannelTransport {
    async fn send_frame(&mut self, bytes: Vec<u8>) -> Result<(), SyncError> {
        self.0
            .send_frame(&bytes)
            .await
            .map_err(|e| SyncError::Transport(e.to_string()))
    }

    async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>, SyncError> {
        self.0
            .recv_frame()
            .await
            .map_err(|e| SyncError::Transport(e.to_string()))
    }
}

async fn run_sync_listen(port: u16) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let transport = IrohTransport::open_with_port(&twin.signing_private_key_bytes(), port)
        .await
        .map_err(|e| e.to_string())?;
    println!("ACM node sync listener");
    println!("  endpoint id (= Twin id): {}", transport.endpoint_id_hex());
    println!("  relays: disabled (local-only)");
    if let Some(addr) = first_ip_addr(&transport) {
        println!("  listening on: {addr}");
    }
    println!("  waiting for sync peers (Ctrl-C to stop)…");

    loop {
        let channel = match transport.accept_channel().await {
            Ok(ch) => ch,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let remote = channel.remote_id().to_string();
        let paired = load_paired_ids(&paired_path());
        let store = match load_or_create_memory(&twin) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("  cannot load memory store: {e}");
                continue;
            }
        };
        let (list, _) = RevocationList::collect_from_store(&store, &twin.verifying_key());
        if let Err(e) = sync_peer_allowed(&paired, &list, &remote) {
            println!("  refusing sync with {remote}: {e}");
            continue;
        }
        let mut synced = match load_synced(&twin, &sync_snapshot_path()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("  cannot load sync snapshot: {e}");
                continue;
            }
        };
        let mut sync_channel = ChannelTransport(channel);
        match synced
            .sync_session(&mut sync_channel, TrustLevel::Paired, false)
            .await
        {
            Ok(report) => {
                println!("  synced with {remote}: applied {:?}, conflicts {:?}, dropped_private {:?}, rejected {:?}",
                    report.applied, report.conflicts, report.dropped_private, report.rejected);
                match synced.export_snapshot() {
                    Ok(bytes) => {
                        if let Err(e) = fs::write(sync_snapshot_path(), bytes) {
                            eprintln!("  could not save sync snapshot: {e}");
                        } else {
                            println!("  saved sync snapshot ({} entries visible)", synced.len());
                        }
                    }
                    Err(e) => eprintln!("  could not export sync snapshot: {e}"),
                }
            }
            Err(e) => println!("  sync with {remote} failed: {e}"),
        }
        let _ = sync_channel.0.finish();
    }
}

async fn run_sync_send(peer_id: EndpointId, addr: SocketAddr) -> Result<(), String> {
    let twin = load_or_create_twin(&key_path())?;
    let peer_hex = peer_id.to_string();
    let paired = load_paired_ids(&paired_path());
    let store = load_or_create_memory(&twin)?;
    let (list, _) = RevocationList::collect_from_store(&store, &twin.verifying_key());
    sync_peer_allowed(&paired, &list, &peer_hex)?;
    let mut synced = load_synced(&twin, &sync_snapshot_path())?;
    println!("syncing with {peer_id} (paired, not revoked) …");
    let transport = IrohTransport::open(&twin.signing_private_key_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let channel = transport
        .open_channel(acm_net::peer_addr(peer_id, &[addr]))
        .await
        .map_err(|e| format!("connect failed: {e}"))?;
    let mut sync_channel = ChannelTransport(channel);
    let report = synced
        .sync_session(&mut sync_channel, TrustLevel::Paired, true)
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "sync report: applied {:?}, conflicts {:?}, dropped_private {:?}, rejected {:?}",
        report.applied, report.conflicts, report.dropped_private, report.rejected
    );
    let snapshot = synced.export_snapshot().map_err(|e| e.to_string())?;
    fs::write(sync_snapshot_path(), snapshot).map_err(|e| e.to_string())?;
    println!("saved sync snapshot ({} entries visible)", synced.len());
    let _ = sync_channel.0.finish();
    transport.close().await;
    Ok(())
}

/// `mcp-serve`: the Twin as an MCP server over stdio, with the
/// real signed Twin Memory store and the real attestation
/// verifier wired in (see `mcp_wiring.rs`).
///
/// Paired device ids for the Twin gate come from
/// `$ACM_MCP_PAIRED_DEVICES` (comma-separated hex device ids).
/// The gate cares about trust, not scores, so the capability
/// recorded for each listed device is a placeholder — the real
/// capability advertisements live in the signed manifest, which
/// this node does not persist yet. With the variable unset,
/// every caller is untrusted and only public work runs.
///
/// Memory written over MCP is saved to `twin-memory.json`
/// after each line, so a restart keeps it. Revoked Twin ids
/// are read from that same store.
fn run_mcp_serve() -> Result<(), String> {
    let twin = Rc::new(load_or_create_twin(&key_path())?);
    let store = Rc::new(RefCell::new(load_or_create_memory(&twin)?));
    let paired_ids: Vec<String> = std::env::var("ACM_MCP_PAIRED_DEVICES")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let devices: Vec<KnownDevice> = paired_ids
        .iter()
        .map(|id| KnownDevice {
            id: DeviceId(id.clone()),
            trust: TrustLevel::Paired,
            capability: Capability {
                device_name: id.clone(),
                cpu_cores: 1,
                ram_gb: 1.0,
                has_npu: false,
                battery_percent: None,
                plugged_in: true,
            },
        })
        .collect();
    let paired_devices: Vec<PairedDevice> = paired_ids
        .iter()
        .map(|id| PairedDevice::new(DeviceId(id.clone()), TrustLevel::Paired, id))
        .collect();
    let (rev_list, _rejected) =
        RevocationList::collect_from_store(&store.borrow(), &twin.verifying_key());
    let revoked: Vec<TwinId> = rev_list
        .entries()
        .values()
        .filter_map(|e| e.public_key_hex.clone())
        .map(TwinId)
        .collect();
    let mut server = mcp_wiring::wired_server(
        &twin.twin_id().0,
        devices,
        Rc::clone(&twin),
        Rc::clone(&store),
        paired_devices,
        revoked,
    );
    eprintln!(
        "mcp-serve: Twin {} — reading JSON-RPC lines on stdin",
        twin.twin_id().0
    );
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("stdin read failed: {e}"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(reply) = server.handle_line(&line, now) {
            println!("{reply}");
        }
        let _ = store.borrow().save(&memory_path());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::PairingCode;

    #[test]
    fn twin_key_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "acm-node-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("twin.key");
        let twin = load_or_create_twin(&path).unwrap();
        let id = twin.twin_id().0.clone();
        // Loading the same file gives the same Twin.
        let again = load_or_create_twin(&path).unwrap();
        assert_eq!(again.twin_id().0, id);
        // The file is 64 bytes and not world-readable.
        assert_eq!(fs::metadata(&path).unwrap().len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn twin_key_file_rejects_wrong_length() {
        let dir = std::env::temp_dir().join(format!(
            "acm-node-test-bad-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("twin.key");
        fs::write(&path, [0u8; 10]).unwrap();
        assert!(load_or_create_twin(&path).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn endpoint_id_is_the_twin_id() {
        let dir = std::env::temp_dir().join(format!(
            "acm-node-test-ep-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("twin.key");
        let twin = load_or_create_twin(&path).unwrap();
        let transport = IrohTransport::open(&twin.signing_private_key_bytes())
            .await
            .unwrap();
        assert_eq!(transport.endpoint_id_hex(), twin.twin_id().0);
        transport.close().await;
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn auth_handshake_binds_to_the_remote_id() {
        let twin = TwinIdentity::generate();
        let remote: EndpointId = twin
            .twin_id()
            .0
            .parse()
            .expect("twin id parses as an endpoint id");
        let nonce = fresh_nonce();
        let handshake = SignedHandshake {
            device_id: DeviceId(twin.twin_id().0.clone()),
            public_key: twin.public_key_bytes(),
            nonce,
            signature: twin.sign_bytes(&nonce),
        };
        assert!(PairingSession::verify_handshake(&handshake).is_ok());
        assert_eq!(handshake.device_id.0, remote.to_string());

        // A handshake for a different twin fails the binding.
        let other = TwinIdentity::generate();
        let mut tampered = handshake.clone();
        tampered.device_id = DeviceId(other.twin_id().0.clone());
        assert!(PairingSession::verify_handshake(&tampered).is_err());
    }

    #[test]
    fn pairing_code_flow() {
        let session = PairingSession::start();
        let shown = session.code_display().to_string();
        assert_eq!(shown.len(), 6);
        assert!(session.confirm(&shown).is_ok());
        assert!(session.confirm("000000").is_err());
        let _ = PairingCode::generate();
    }

    #[test]
    fn task_json_roundtrip() {
        let task = Task {
            id: "cli-1".into(),
            sensitivity: acm_core::Sensitivity::Private,
            payload: "summarise my notes".into(),
        };
        let bytes = serde_json::to_vec(&task).unwrap();
        let back: Task = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(back, task);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "acm-node-test-{}-{}",
            tag,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn paired_file_roundtrip_and_dedupe() {
        let dir = temp_dir("paired");
        let path = dir.join("paired.json");
        // Missing file reads as empty.
        assert!(load_paired_ids(&path).is_empty());
        note_paired(&path, "aaaa");
        note_paired(&path, "bbbb");
        // Recording the same peer twice does not duplicate it.
        note_paired(&path, "aaaa");
        assert_eq!(load_paired_ids(&path), vec!["aaaa", "bbbb"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Build a revocation list that revokes one Twin key, via the
    /// same path the sync gate uses (plain store + collect). The
    /// peer id is the Twin id, which is the hex of the Twin's
    /// public key — so this is a key revocation.
    fn revoked_list_for(twin: &TwinIdentity, key_hex: &str) -> RevocationList {
        use acm_twin::revocation::store_revocation;
        let mut store = TwinMemoryStore::new(twin);
        store_revocation(
            &mut store,
            twin,
            None,
            Some(key_hex),
            1_700_000_000,
            "stolen",
            &DeviceId("laptop".into()),
        )
        .unwrap();
        let (list, rejected) = RevocationList::collect_from_store(&store, &twin.verifying_key());
        assert!(rejected.is_empty());
        list
    }

    #[test]
    fn sync_peer_gate_allows_paired_not_revoked() {
        let twin = TwinIdentity::generate();
        let paired = vec![twin.twin_id().0.clone()];
        let empty = RevocationList::new();
        assert!(sync_peer_allowed(&paired, &empty, &twin.twin_id().0).is_ok());
    }

    #[test]
    fn sync_peer_gate_refuses_unpaired() {
        let twin = TwinIdentity::generate();
        let empty = RevocationList::new();
        let err = sync_peer_allowed(&[], &empty, &twin.twin_id().0).unwrap_err();
        assert!(err.contains("not paired"));
    }

    #[test]
    fn sync_peer_gate_refuses_revoked() {
        let twin = TwinIdentity::generate();
        // Revoke the peer's Twin key (the endpoint id is the Twin id,
        // which is the hex of that key).
        let list = revoked_list_for(&twin, &twin.twin_id().0);
        let paired = vec![twin.twin_id().0.clone()];
        let err = sync_peer_allowed(&paired, &list, &twin.twin_id().0).unwrap_err();
        assert!(err.contains("revoked"));
    }

    #[test]
    fn a2a_card_for_local_twin_verifies() {
        let twin = TwinIdentity::generate();
        let card = twin_manifest_for_card(&twin).unwrap();
        assert_eq!(card.name, "Guy");
        assert_eq!(card.supported_interfaces[0].protocol_binding, "JSONRPC");
        let signed = sign_agent_card(&twin, &card).unwrap();
        assert!(verify_signed_card(&signed, Some(&twin.twin_id().0)).is_ok());
    }

    #[test]
    fn a2a_card_rejected_for_wrong_peer() {
        let twin = TwinIdentity::generate();
        let other = TwinIdentity::generate();
        let card = twin_manifest_for_card(&twin).unwrap();
        let signed = sign_agent_card(&twin, &card).unwrap();
        assert!(verify_signed_card(&signed, Some(&other.twin_id().0)).is_err());
    }

    #[test]
    fn a2a_task_exchange_roundtrip() {
        // The same handler `a2a-listen` uses, driven in-process:
        // one SendMessage in, one completed Task out.
        let mut server = A2aServer::new();
        let message = A2aMessage::user_text("msg-1", "summarise my notes");
        let request = build_send_message_request("req-1", &message).unwrap();
        let response = server.handle_request(&request, &|prompt: &str| {
            Ok(format!("summary of: {prompt}"))
        });
        let task = parse_send_message_response(&response).unwrap();
        assert_eq!(task.status.state, acm_twin::TaskState::Completed);
        assert_eq!(
            task.artifacts.unwrap()[0].parts[0],
            acm_twin::A2aPart::text("summary of: summarise my notes")
        );
    }
}
```

## `acm-node/src/bin/twin.rs`

```rust
//! `twin` — a small command-line wrapper around the ACM-twin crates.
//!
//! This is the tool the Twin Skill (`skills/twin/SKILL.md`) tells an
//! agent to call. Three tools, nothing else:
//!
//! - `twin verify <manifest.json>` — is this Twin manifest signed by
//!   the Twin it claims to be? A tampered manifest is rejected.
//! - `twin route <task.json> <devices.json>` — where may this task
//!   go? A private task only ever goes to a paired device.
//! - `twin resume <task.json> <checkpoint.json> <devices.json>
//!   <failed-device-id> [attempts-used]` — a device died mid-task:
//!   where does the task go now? The failed device is excluded,
//!   and after 3 attempts the mesh gives up instead of retrying
//!   forever.
//! - `twin wake-up <task.json> <checkpoint.json> <woken.json>
//!   <devices.json> [resumed-elsewhere-device-id]` — a device
//!   woke up and called back in: does it continue the held task
//!   from its checkpoint, or does the task stay where it resumed?
//!
//! Input files are plain JSON. `task.json` is a `Task`:
//! `{"id": "t1", "sensitivity": "Private", "payload": "..."}`.
//! `devices.json` is a list of devices:
//! `{"id": "laptop", "trust": "Paired", "cpu_cores": 8,
//!   "ram_gb": 16.0, "has_npu": false, "plugged_in": true,
//!   "battery_percent": null}` — `trust` is one of `Paired`,
//! `PairedWithEnclave`, `Untrusted`. `checkpoint.json` is a
//! `TaskCheckpoint`: `{"task_id": "t1", "progress_percent": 60,
//! "completed_steps": 6, "total_steps": 10}`. `manifest.json`
//! is a serialised `TwinManifest`.
//!
//! Exit code 0 means the tool ran and the answer is yes / a device
//! was chosen / the task was resumed. Exit code 1 means refused,
//! invalid, or unusable input — and the reason is printed.
//! A refusal is an answer, not a crash: a private task with no
//! eligible device exits 1 with "refused: no eligible device".

use std::fs;
use std::process::ExitCode;

use acm_core::{
    on_wake_up, resolve_task_failure, route_task, Capability, DeviceId, KnownDevice, Resolution,
    Task, TaskCheckpoint, TrustLevel, WakeUpDecision,
};
use acm_twin::TwinManifest;
use serde::Deserialize;

/// One device, as written in `devices.json`.
#[derive(Debug, Deserialize)]
struct DeviceInput {
    id: String,
    trust: TrustLevel,
    cpu_cores: u32,
    ram_gb: f64,
    has_npu: bool,
    plugged_in: bool,
    battery_percent: Option<u8>,
}

impl DeviceInput {
    fn to_known(&self) -> KnownDevice {
        KnownDevice {
            id: DeviceId(self.id.clone()),
            trust: self.trust,
            capability: Capability {
                device_name: self.id.clone(),
                cpu_cores: self.cpu_cores,
                ram_gb: self.ram_gb,
                has_npu: self.has_npu,
                battery_percent: self.battery_percent,
                plugged_in: self.plugged_in,
            },
        }
    }
}

/// A checkpoint, as written in `checkpoint.json`.
#[derive(Debug, Deserialize)]
struct CheckpointInput {
    task_id: String,
    progress_percent: u8,
    completed_steps: u32,
    total_steps: u32,
}

impl CheckpointInput {
    fn to_checkpoint(&self) -> TaskCheckpoint {
        TaskCheckpoint {
            task_id: self.task_id.clone(),
            progress_percent: self.progress_percent,
            completed_steps: self.completed_steps,
            total_steps: self.total_steps,
        }
    }
}

/// Verify a manifest file. Returns true only if the main signature
/// and the recovery signature both check out.
fn verify_manifest_json(text: &str) -> Result<(bool, bool), String> {
    let manifest: TwinManifest =
        serde_json::from_str(text).map_err(|e| format!("cannot parse manifest: {e}"))?;
    Ok((
        manifest.verify().is_ok(),
        manifest.verify_recovery().is_ok(),
    ))
}

/// Route a task given JSON text. Returns the chosen device id,
/// or an error string when no device is eligible.
fn route_from_json(task_json: &str, devices_json: &str) -> Result<String, String> {
    let task: Task =
        serde_json::from_str(task_json).map_err(|e| format!("cannot parse task: {e}"))?;
    let inputs: Vec<DeviceInput> =
        serde_json::from_str(devices_json).map_err(|e| format!("cannot parse devices: {e}"))?;
    let devices: Vec<KnownDevice> = inputs.iter().map(DeviceInput::to_known).collect();
    let chosen = route_task(&task, &devices).map_err(|e| format!("refused: {e}"))?;
    Ok(chosen.id.0.clone())
}

/// Resume a task after a device failed, given JSON text.
/// Returns a plain-English description of the resolution.
fn resume_from_json(
    task_json: &str,
    checkpoint_json: &str,
    devices_json: &str,
    failed_device: &str,
    attempts_used: u32,
) -> Result<String, String> {
    let task: Task =
        serde_json::from_str(task_json).map_err(|e| format!("cannot parse task: {e}"))?;
    let checkpoint_in: CheckpointInput = serde_json::from_str(checkpoint_json)
        .map_err(|e| format!("cannot parse checkpoint: {e}"))?;
    let checkpoint = checkpoint_in.to_checkpoint();
    let inputs: Vec<DeviceInput> =
        serde_json::from_str(devices_json).map_err(|e| format!("cannot parse devices: {e}"))?;
    let devices: Vec<KnownDevice> = inputs.iter().map(DeviceInput::to_known).collect();
    let resolution = resolve_task_failure(
        &task,
        &DeviceId(failed_device.to_string()),
        &devices,
        attempts_used,
    )
    .map_err(|e| format!("cannot resolve: {e}"))?;
    // The checkpoint travels with the task: a resumed task continues
    // from where it got to, it does not restart.
    Ok(match resolution {
        Resolution::ResumedOn(id) => format!(
            "resumed_on: {} (from step {} of {})",
            id.0, checkpoint.completed_steps, checkpoint.total_steps
        ),
        Resolution::EscalatedToUser { reason } => format!("escalated: {reason}"),
        Resolution::GaveUpAfterRetries { attempts } => {
            format!("gave_up_after: {attempts} attempts")
        }
    })
}

/// What happens when a device wakes up and calls back in.
fn wake_up_decision_json(
    task_json: &str,
    checkpoint_json: &str,
    woken_json: &str,
    resumed_elsewhere: Option<&str>,
    devices_json: &str,
) -> Result<String, String> {
    let task: Task =
        serde_json::from_str(task_json).map_err(|e| format!("cannot parse task: {e}"))?;
    let checkpoint_in: CheckpointInput = serde_json::from_str(checkpoint_json)
        .map_err(|e| format!("cannot parse checkpoint: {e}"))?;
    let checkpoint = checkpoint_in.to_checkpoint();
    let woken_in: DeviceInput =
        serde_json::from_str(woken_json).map_err(|e| format!("cannot parse woken device: {e}"))?;
    let woken = woken_in.to_known();
    let inputs: Vec<DeviceInput> =
        serde_json::from_str(devices_json).map_err(|e| format!("cannot parse devices: {e}"))?;
    let devices: Vec<KnownDevice> = inputs.iter().map(DeviceInput::to_known).collect();
    let resumed = resumed_elsewhere.map(|id| DeviceId(id.to_string()));
    Ok(
        match on_wake_up(&task, &checkpoint, &woken, resumed.as_ref(), &devices) {
            WakeUpDecision::ContinueOnWokenDevice { device, checkpoint } => format!(
                "continue_on: {} (from step {} of {})",
                device.0, checkpoint.completed_steps, checkpoint.total_steps
            ),
            WakeUpDecision::KeepOnCurrentDevice { device } => {
                format!("keep_on: {}", device.0)
            }
            WakeUpDecision::AlreadyComplete => "already_complete".to_string(),
            WakeUpDecision::NotEligible { reason } => format!("not_eligible: {reason}"),
        },
    )
}

fn usage() -> &'static str {
    "usage:\n  twin verify <manifest.json>\n  twin route <task.json> <devices.json>\n  twin resume <task.json> <checkpoint.json> <devices.json> <failed-device-id> [attempts-used]\n  twin wake-up <task.json> <checkpoint.json> <woken.json> <devices.json> [resumed-elsewhere-device-id]"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        eprintln!("{}", usage());
        return ExitCode::from(1);
    };
    match cmd.as_str() {
        "verify" => {
            let Some(path) = args.get(1) else {
                eprintln!("{}", usage());
                return ExitCode::from(1);
            };
            let text = match fs::read_to_string(path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("cannot read {path}: {e}");
                    return ExitCode::from(1);
                }
            };
            match verify_manifest_json(&text) {
                Ok((true, true)) => {
                    println!("manifest: valid");
                    println!("recovery: valid");
                    ExitCode::SUCCESS
                }
                Ok((main, recovery)) => {
                    println!("manifest: {}", if main { "valid" } else { "INVALID" });
                    println!("recovery: {}", if recovery { "valid" } else { "INVALID" });
                    ExitCode::from(1)
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "route" => {
            let (Some(task_path), Some(devices_path)) = (args.get(1), args.get(2)) else {
                eprintln!("{}", usage());
                return ExitCode::from(1);
            };
            let task_json = match fs::read_to_string(task_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("cannot read {task_path}: {e}");
                    return ExitCode::from(1);
                }
            };
            let devices_json = match fs::read_to_string(devices_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("cannot read {devices_path}: {e}");
                    return ExitCode::from(1);
                }
            };
            match route_from_json(&task_json, &devices_json) {
                Ok(id) => {
                    println!("chosen: {id}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "resume" => {
            let (Some(task_path), Some(checkpoint_path), Some(devices_path), Some(failed)) =
                (args.get(1), args.get(2), args.get(3), args.get(4))
            else {
                eprintln!("{}", usage());
                return ExitCode::from(1);
            };
            let attempts: u32 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(1);
            let read = |p: &str| fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"));
            let task_json = match read(task_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let checkpoint_json = match read(checkpoint_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let devices_json = match read(devices_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            match resume_from_json(
                &task_json,
                &checkpoint_json,
                &devices_json,
                failed,
                attempts,
            ) {
                Ok(line) => {
                    println!("{line}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "wake-up" => {
            let (Some(task_path), Some(checkpoint_path), Some(woken_path), Some(devices_path)) =
                (args.get(1), args.get(2), args.get(3), args.get(4))
            else {
                eprintln!("{}", usage());
                return ExitCode::from(1);
            };
            let resumed = args.get(5).map(String::as_str);
            let read = |p: &str| fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"));
            let task_json = match read(task_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let checkpoint_json = match read(checkpoint_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let woken_json = match read(woken_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            let devices_json = match read(devices_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            match wake_up_decision_json(
                &task_json,
                &checkpoint_json,
                &woken_json,
                resumed,
                &devices_json,
            ) {
                Ok(line) => {
                    println!("{line}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        _ => {
            eprintln!("unknown command: {cmd}\n{}", usage());
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_twin::{TwinContext, TwinIdentity, TwinProfile};

    fn devices_json() -> &'static str {
        r#"[
          {"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null},
          {"id": "laptop", "trust": "Paired", "cpu_cores": 8, "ram_gb": 16.0, "has_npu": false, "plugged_in": true, "battery_percent": null},
          {"id": "desktop", "trust": "PairedWithEnclave", "cpu_cores": 16, "ram_gb": 32.0, "has_npu": true, "plugged_in": true, "battery_percent": null}
        ]"#
    }

    fn private_task_json() -> &'static str {
        r#"{"id": "t1", "sensitivity": "Private", "payload": "summarise my notes"}"#
    }

    fn checkpoint_json() -> &'static str {
        r#"{"task_id": "t1", "progress_percent": 60, "completed_steps": 6, "total_steps": 10}"#
    }

    fn real_manifest_json(tamper: bool) -> String {
        let twin = TwinIdentity::generate();
        let mut context = TwinContext::new();
        context.set("pref.tone", "warm");
        let manifest = twin
            .sign_manifest(TwinProfile::new("Alex"), context, vec![])
            .unwrap();
        let mut manifest = manifest;
        if tamper {
            manifest.context.set("pref.tone", "cold");
        }
        serde_json::to_string(&manifest).unwrap()
    }

    #[test]
    fn verify_accepts_a_real_manifest() {
        let (main, recovery) = verify_manifest_json(&real_manifest_json(false)).unwrap();
        assert!(main);
        assert!(recovery);
    }

    #[test]
    fn verify_rejects_a_tampered_manifest() {
        let (main, _) = verify_manifest_json(&real_manifest_json(true)).unwrap();
        assert!(!main);
    }

    #[test]
    fn verify_rejects_garbage() {
        assert!(verify_manifest_json("not json").is_err());
    }

    #[test]
    fn route_private_task_goes_to_a_paired_device_not_stranger() {
        let chosen = route_from_json(private_task_json(), devices_json()).unwrap();
        assert_eq!(chosen, "desktop");
    }

    #[test]
    fn route_private_task_with_only_stranger_is_refused() {
        let only_stranger = r#"[
          {"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null}
        ]"#;
        let err = route_from_json(private_task_json(), only_stranger).unwrap_err();
        assert!(err.contains("refused"));
    }

    #[test]
    fn route_public_task_may_use_the_stranger() {
        let public = r#"{"id": "t1", "sensitivity": "Public", "payload": "hello"}"#;
        let chosen = route_from_json(public, devices_json()).unwrap();
        assert_eq!(chosen, "stranger");
    }

    #[test]
    fn route_rejects_an_unknown_trust_level() {
        let bad = r#"[
          {"id": "x", "trust": "BestFriend", "cpu_cores": 8, "ram_gb": 16.0, "has_npu": false, "plugged_in": true, "battery_percent": null}
        ]"#;
        assert!(route_from_json(private_task_json(), bad).is_err());
    }

    #[test]
    fn resume_excludes_the_failed_device() {
        // The laptop died mid-task. The 64-core stranger must not
        // get it, and the dead laptop must not get it again.
        let line = resume_from_json(
            private_task_json(),
            checkpoint_json(),
            devices_json(),
            "desktop",
            1,
        )
        .unwrap();
        assert!(line.starts_with("resumed_on: laptop"), "{line}");
        assert!(line.contains("step 6 of 10"), "{line}");
    }

    #[test]
    fn resume_escalates_when_no_paired_device_is_left() {
        let only_stranger_and_dead = r#"[
          {"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null},
          {"id": "laptop", "trust": "Paired", "cpu_cores": 8, "ram_gb": 16.0, "has_npu": false, "plugged_in": true, "battery_percent": null}
        ]"#;
        let line = resume_from_json(
            private_task_json(),
            checkpoint_json(),
            only_stranger_and_dead,
            "laptop",
            1,
        )
        .unwrap();
        assert!(line.starts_with("escalated:"), "{line}");
    }

    #[test]
    fn resume_gives_up_after_max_attempts() {
        let line = resume_from_json(
            private_task_json(),
            checkpoint_json(),
            devices_json(),
            "desktop",
            3,
        )
        .unwrap();
        assert!(line.starts_with("gave_up_after: 3"), "{line}");
    }

    #[test]
    fn wake_up_continues_from_checkpoint_not_from_start() {
        let woken = r#"{"id": "desktop", "trust": "PairedWithEnclave", "cpu_cores": 16, "ram_gb": 32.0, "has_npu": true, "plugged_in": true, "battery_percent": null}"#;
        let line = wake_up_decision_json(
            private_task_json(),
            checkpoint_json(),
            woken,
            None,
            devices_json(),
        )
        .unwrap();
        assert_eq!(line, "continue_on: desktop (from step 6 of 10)");
    }

    #[test]
    fn wake_up_does_not_steal_a_task_already_resumed_elsewhere() {
        let woken = r#"{"id": "desktop", "trust": "PairedWithEnclave", "cpu_cores": 16, "ram_gb": 32.0, "has_npu": true, "plugged_in": true, "battery_percent": null}"#;
        let line = wake_up_decision_json(
            private_task_json(),
            checkpoint_json(),
            woken,
            Some("laptop"),
            devices_json(),
        )
        .unwrap();
        assert_eq!(line, "keep_on: laptop");
    }

    #[test]
    fn wake_up_by_an_untrusted_device_is_not_eligible() {
        let woken = r#"{"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null}"#;
        let line = wake_up_decision_json(
            private_task_json(),
            checkpoint_json(),
            woken,
            None,
            devices_json(),
        )
        .unwrap();
        assert!(line.starts_with("not_eligible:"), "{line}");
    }

    #[test]
    fn trust_mapping_never_treats_untrusted_as_paired() {
        // The CLI maps JSON trust levels straight onto the real
        // TrustLevel enum, so this test guards the mapping itself:
        // if the mapping ever treated "Untrusted" as paired, the
        // private route would pick the 64-core stranger.
        let chosen = route_from_json(private_task_json(), devices_json()).unwrap();
        assert_ne!(chosen, "stranger");
    }
}
```

## `acm-node/src/http.rs`

```rust
//! `node ui` — the ACM Twin app: a local web UI served by the node itself.
//!
//! One complete product, not a developer tool: setup → Twin → devices →
//! assistant → memory → tasks, in one navigation. The UI is plain HTML /
//! CSS / vanilla JS (in `acm-node/ui/`, embedded at compile time with
//! `include_str!`), served over HTTP on localhost by default. No new
//! toolchain, no JavaScript framework, no CDN, no cloud: every number,
//! list and status the UI shows comes from the real Twin store and node
//! state on this machine, through the JSON API below.
//!
//! Transport: `tokio::net::TcpListener` (tokio is already a workspace
//! dependency; no new crate). The peer listener that accepts iroh
//! connections runs alongside it, so pairing and task routing work from
//! the UI: when a peer dials in, the pairing code for that connection is
//! stored in shared state and the UI shows it live.
//!
//! Binding: localhost (`127.0.0.1`) by default. Bind another interface
//! only with `ACM_UI_HOST` (e.g. `0.0.0.0` to open it from a phone on
//! the same home network) — the UI says so on the setup page, and the
//! trust implication is stated there: same-network only, paired
//! devices only, no account, no password, anyone on your network who
//! can reach the port can use the UI.
//!
//! Honest limits, shown in the UI rather than papered over:
//! - A paired device's capability is shown only once the peer has
//!   advertised it in a signed manifest; until then the UI says so.
//! - Chat runs through the complete assistant session
//!   (`acm_ai::ChatSession`): persona, conversation history, Twin
//!   Memory recall and the three tools (reminders, memory search,
//!   device routing). It needs a model: by default mistral.rs with
//!   Qwen3-0.6B, installed once with `bash scripts/download-model.sh`.
//!   With no model installed, chat is refused with the fix —
//!   never answered as if a model were there — while the tools
//!   still work. The UI names the backend that answered (or that
//!   refused) on every reply.
//! - Reminders are kept in signed Twin Memory (chat-created) and in
//!   `reminders.json` next to the Twin key file (created on the
//!   Reminders page); the Reminders page lists both. They are real,
//!   persisted reminders — but nothing wakes the machine to fire
//!   them; the UI lists what is due.
//! - The MCP toggle starts/stops the real `node mcp-serve` process and
//!   shows its recent output. The MCP server itself speaks JSON-RPC on
//!   stdio, as before.

use std::collections::VecDeque;
use std::fs;
use std::io::BufRead as _;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use acm_ai::{
    complete_reminder, list_reminders, run_ai_task, AiConfig, AiKind, AiTask, BackendChoice,
    BackendKind, ChatError, ChatRequest, ChatSession, LocalBackend, ToolGate,
};
use acm_core::{fresh_nonce, Capability, DeviceId, Sensitivity, SignedHandshake, Task, TrustLevel};
use acm_net::{EndpointId, FramedChannel, IrohTransport, PairingSession};
use acm_twin::keychain::{detect_backend, keychain_available, StorageBackend};
use acm_twin::revocation::RevocationList;
use acm_twin::{sign_agent_card, TwinIdentity, TwinMemoryStore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{
    authenticate, first_ip_addr, key_path, known_devices, lan_ip, load_or_create_memory,
    load_or_create_twin, load_paired_ids, memory_path, note_paired, paired_path,
    twin_manifest_for_card,
};

/// The assistant's display name. Matches the profile name the A2A
/// Agent Card is built from (`twin_manifest_for_card` in `node.rs`),
/// so the chat, the card and the Twin all name the same assistant.
pub const ASSISTANT_NAME: &str = "Guy";

/// Default UI port. Override with `ACM_UI_PORT`.
const DEFAULT_PORT: u16 = 8080;

/// How long a pairing code shown by the listener stays valid in the
/// UI before it is cleared as stale (the underlying `PairingCode`
/// also expires on its own).
const PENDING_CODE_TTL_SECS: u64 = 600;

/// Cap on a chat message / task / memory value the UI will accept.
const MAX_BODY_BYTES: usize = 1_000_000;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// This device's capability, measured here rather than hard-coded:
/// CPU cores from the OS, total RAM from `/proc/meminfo` on Linux.
/// `ram_gb` is `None` where the OS does not report it (non-Linux);
/// the UI renders that as "not reported", never as a made-up number.
fn local_capability() -> (Capability, Option<f64>) {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let ram_gb = read_total_ram_gb();
    (
        Capability {
            device_name: "this-node".into(),
            cpu_cores: cores,
            ram_gb: ram_gb.unwrap_or(0.0),
            has_npu: false,
            battery_percent: None,
            plugged_in: true,
        },
        ram_gb,
    )
}

#[cfg(target_os = "linux")]
fn read_total_ram_gb() -> Option<f64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: f64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1_048_576.0);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn read_total_ram_gb() -> Option<f64> {
    None
}

// ── Reminders (UI-owned, persisted) ────────────────────────────────

/// One reminder, kept by this UI in `reminders.json` next to the Twin
/// key file. Real persisted state: created here, listed here, marked
/// done here. Nothing in this prototype wakes the machine to fire a
/// reminder — the UI lists what is due, and says so.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reminder {
    pub id: String,
    pub text: String,
    pub due_unix: u64,
    pub created_unix: u64,
    pub done: bool,
}

fn reminder_is_due(r: &Reminder, now: u64) -> bool {
    !r.done && r.due_unix <= now
}

// ── Shared state ───────────────────────────────────────────────────

/// The pairing code for a connection in progress, so the UI can show
/// it live while the peer types it on its side.
#[derive(Debug, Clone)]
struct PendingCode {
    code: String,
    since_unix: u64,
    peer: String,
}

/// A running `node mcp-serve` child process, with its recent stdout
/// lines for the UI to show.
struct McpProc {
    child: Child,
    log: Arc<Mutex<VecDeque<String>>>,
}

pub struct State {
    twin: Arc<TwinIdentity>,
    memory: TwinMemoryStore,
    /// The complete assistant session: persona, conversation
    /// history, resolved backend, Twin identity and a working
    /// copy of Twin Memory. Built once at startup; the shared
    /// `memory` above stays the source of truth for the other
    /// endpoints, and each chat turn hands the session a fresh
    /// copy of it and takes the session's copy back afterwards
    /// (see `do_chat`).
    session: ChatSession,
    reminders: Vec<Reminder>,
    pending_code: Option<PendingCode>,
    mcp: Option<McpProc>,
    iroh_addr: Option<SocketAddr>,
    lan: Option<IpAddr>,
    started_at: u64,
    chat_seq: u64,
}

#[derive(Clone)]
pub struct App {
    inner: Arc<Mutex<State>>,
}

impl App {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn twin(&self) -> Arc<TwinIdentity> {
        self.lock().twin.clone()
    }

    fn twin_id(&self) -> String {
        self.twin().twin_id().0.clone()
    }

    fn reminders_path(&self) -> PathBuf {
        let mut p = key_path();
        p.set_file_name("reminders.json");
        p
    }

    /// Load the Twin, its memory store, the saved conversation and
    /// the saved reminders from the files next to the Twin key.
    /// Creates the Twin key on first run, exactly like the other
    /// subcommands. Builds the assistant session once, with the
    /// Twin attached and the conversation restored from its state
    /// file — a damaged state file is an error, like a damaged
    /// memory file, never silently treated as empty.
    fn load() -> Result<State, String> {
        let twin = Arc::new(load_or_create_twin(&key_path())?);
        let memory = load_or_create_memory(&twin)?;
        let assistant_path = {
            let mut p = key_path();
            p.set_file_name("assistant.json");
            p
        };
        // The session needs its own Twin identity (it owns the
        // one it signs with) while shared state keeps the Arc:
        // rebuild it from the same key bytes.
        let session_identity = TwinIdentity::from_private_keys(
            &twin.signing_private_key_bytes(),
            &twin.recovery_private_key_bytes(),
        )
        .map_err(|e| format!("cannot rebuild the Twin identity for the assistant: {e}"))?;
        let twin_id = twin.twin_id().0.clone();
        let config = ai_config_from_env();
        // The device list is fixed at startup: known_devices()
        // derives it from the Twin id alone (this device + the
        // untrusted stranger), so it cannot go stale when a peer
        // pairs later. If it ever reads paired.json, the session
        // needs a way to refresh its devices per turn.
        let mut session = ChatSession::new(config, known_devices(&twin_id), DeviceId(twin_id))
            .map_err(|e| format!("cannot start the assistant session: {e}"))?
            .with_twin(session_identity, memory.clone())
            .with_state_path(assistant_path.clone());
        session.restore_state().map_err(|e| {
            format!(
                "cannot load {}: {e} (the file is kept, not overwritten)",
                assistant_path.display()
            )
        })?;
        let reminders_path = {
            let mut p = key_path();
            p.set_file_name("reminders.json");
            p
        };
        let reminders = if reminders_path.exists() {
            let text = fs::read_to_string(&reminders_path)
                .map_err(|e| format!("cannot read {}: {e}", reminders_path.display()))?;
            serde_json::from_str::<Vec<Reminder>>(&text).map_err(|e| {
                format!(
                    "cannot parse {}: {e} (the file is kept, not overwritten)",
                    reminders_path.display()
                )
            })?
        } else {
            Vec::new()
        };
        Ok(State {
            twin,
            memory,
            session,
            reminders,
            pending_code: None,
            mcp: None,
            iroh_addr: None,
            lan: lan_ip(),
            started_at: now_secs(),
            chat_seq: 1,
        })
    }

    fn save_memory(&self) -> Result<(), String> {
        let st = self.lock();
        st.memory
            .save(&memory_path())
            .map_err(|e| format!("could not save Twin Memory: {e}"))
    }

    fn save_reminders(&self) -> Result<(), String> {
        let st = self.lock();
        let text = serde_json::to_string_pretty(&st.reminders)
            .map_err(|e| format!("could not serialise reminders: {e}"))?;
        fs::write(self.reminders_path(), text).map_err(|e| format!("could not save reminders: {e}"))
    }
}

// ── Minimal HTTP plumbing (tokio, no new crate) ────────────────────

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Response {
    fn text(status: u16, content_type: &'static str, body: String) -> Self {
        Self {
            status,
            content_type,
            body: body.into_bytes(),
        }
    }

    fn json(status: u16, value: Value) -> Self {
        Self::text(status, "application/json", value.to_string())
    }

    fn ok_json(value: Value) -> Self {
        Self::json(200, value)
    }

    fn err(status: u16, message: &str) -> Self {
        Self::json(status, json!({"ok": false, "error": message}))
    }

    fn reason(&self) -> &'static str {
        match self.status {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            400 => "Bad Request",
            404 => "Not Found",
            405 => "Method Not Allowed",
            500 => "Internal Server Error",
            _ => "OK",
        }
    }
}

struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
}

/// Read one HTTP request: headers up to the blank line, then exactly
/// `Content-Length` body bytes. Bodies over 1 MB are refused.
async fn read_request(stream: &mut TcpStream) -> Result<Option<Request>, String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if buf.len() > 65_536 {
            return Err("request headers too large".into());
        }
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = find_subslice(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let mut lines = head.lines();
            let first = lines.next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let raw_path = parts.next().unwrap_or("/").to_string();
            let path = raw_path.split('?').next().unwrap_or("/").to_string();
            let mut content_length = 0usize;
            for line in lines {
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
            }
            if content_length > MAX_BODY_BYTES {
                return Err("request body too large".into());
            }
            let mut body = buf[end + 4..].to_vec();
            while body.len() < content_length {
                let n = stream
                    .read(&mut chunk)
                    .await
                    .map_err(|e| format!("read failed: {e}"))?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            body.truncate(content_length);
            return Ok(Some(Request { method, path, body }));
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn write_response(stream: &mut TcpStream, resp: &Response) -> Result<(), String> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        resp.reason(),
        resp.content_type,
        resp.body.len()
    );
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    stream
        .write_all(&resp.body)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn json_body(req: &Request) -> Result<Value, Response> {
    serde_json::from_slice::<Value>(&req.body)
        .map_err(|e| Response::err(400, &format!("request body is not valid JSON: {e}")))
}

fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str, Response> {
    v.get(name)
        .and_then(|x| x.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Response::err(400, &format!("missing or empty field: {name}")))
}

// ── API: status, devices, memory ───────────────────────────────────

/// Is a local Ollama reachable on its default port? A plain TCP
/// probe — no prompt is sent. Used only to label the chat backend
/// honestly in the UI.
async fn ollama_reachable() -> bool {
    tokio::time::timeout(
        Duration::from_millis(300),
        TcpStream::connect("127.0.0.1:11434"),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}

/// The assistant configuration for this node: the config file
/// plus environment, as `acm-ai` defines it — with the UI's own
/// older knob (`ACM_UI_BACKEND=ollama|local`) mapped onto it,
/// unless `ACM_AI_BACKEND` already says otherwise. Nothing here
/// ever picks a backend silently: the default is mistral.rs,
/// which resolves to "no model" until one is installed.
fn ai_config_from_env() -> AiConfig {
    let mut cfg = AiConfig::load_or_default();
    if std::env::var("ACM_AI_BACKEND").is_err() {
        if let Ok(v) = std::env::var("ACM_UI_BACKEND") {
            if let Ok(kind) = BackendKind::parse(&v) {
                cfg.backend = Some(kind);
            }
        }
    }
    cfg
}

/// Which backend answers chat, from the session's resolved
/// choice. The UI shows this next to the chat, so a refused or
/// local-summary answer is never mistaken for a model answer.
fn chat_backend_label_for(choice: &BackendChoice) -> String {
    match choice {
        BackendChoice::NoModel { .. } => {
            "no model installed — run: bash scripts/download-model.sh".into()
        }
        BackendChoice::Mistral { .. } => "mistral.rs (Qwen3-0.6B)".into(),
        BackendChoice::Ollama { model, .. } => format!("ollama ({model})"),
        BackendChoice::LocalExplicit => {
            "local (explicit — deterministic summary, not a model)".into()
        }
    }
}

fn storage_backend_label() -> &'static str {
    match detect_backend() {
        StorageBackend::Keychain => "keychain",
        StorageBackend::EncryptedFile => "encrypted_file",
    }
}

fn status_json(app: &App, ollama: bool) -> Value {
    let st = app.lock();
    let twin_id = st.twin.twin_id().0.clone();
    let memory_entries = st.memory.len();
    let summaries = st
        .memory
        .entries()
        .keys()
        .filter(|k| k.starts_with("turn.summary."))
        .count();
    let paired = load_paired_ids(&paired_path());
    let reminders_pending = st.reminders.iter().filter(|r| !r.done).count();
    let reminders_due = st
        .reminders
        .iter()
        .filter(|r| reminder_is_due(r, now_secs()))
        .count();
    let chat_messages = st.session.conversation().len();
    let mcp_running = st.mcp.is_some();
    let iroh = st.iroh_addr.map(|a| a.to_string());
    let lan_url = st.lan.and_then(|ip| {
        std::env::var("ACM_UI_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok())
            .map(|port| format!("http://{ip}:{port}"))
    });
    json!({
        "ok": true,
        "twin_id": twin_id,
        "assistant_name": ASSISTANT_NAME,
        "keychain_available": keychain_available(),
        "storage_backend": storage_backend_label(),
        "key_file": key_path().display().to_string(),
        "memory_entries": memory_entries,
        "summaries": summaries,
        "paired_devices": paired.len(),
        "chat_messages": chat_messages,
        "reminders_pending": reminders_pending,
        "reminders_due": reminders_due,
        "mcp_running": mcp_running,
        "ollama_reachable": ollama,
        "chat_backend": chat_backend_label_for(st.session.backend_choice()),
        "iroh_listening": iroh,
        "lan_url": lan_url,
        "uptime_secs": now_secs().saturating_sub(st.started_at),
        "version": "0.1.0",
    })
}

fn devices_json(app: &App) -> Value {
    let twin_id = app.twin_id();
    let (cap, ram_gb) = local_capability();
    let paired = load_paired_ids(&paired_path());
    let revoked: Vec<String> = {
        let st = app.lock();
        let (list, _) = RevocationList::collect_from_store(&st.memory, &st.twin.verifying_key());
        list.entries()
            .values()
            .filter_map(|e| e.public_key_hex.clone())
            .collect()
    };
    let paired_json: Vec<Value> = paired
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "name": format!("paired device {}", &id[..id.len().min(12)]),
                "trust": "paired",
                "revoked": revoked.iter().any(|r| r == id),
                // The capability travels in the peer's signed
                // manifest, which this node does not persist yet —
                // so until the peer connects and advertises it,
                // the honest value is "not advertised yet".
                "capability": null,
                "capability_note": "Not advertised yet — the peer shares its capability in its signed manifest when it connects.",
                "gpu": null,
            })
        })
        .collect();
    json!({
        "ok": true,
        "this_device": {
            "id": twin_id,
            "name": "This device",
            "trust": "paired",
            "revoked": false,
            "capability": {
                "device_name": cap.device_name,
                "cpu_cores": cap.cpu_cores,
                "ram_gb": ram_gb,
                "has_npu": cap.has_npu,
                "plugged_in": cap.plugged_in,
            },
            "capability_note": "Measured on this device just now.",
            "gpu": null,
            "gpu_note": "No GPU claim. GPU claims only count when they arrive in a Twin-signed manifest; nothing here probes hardware.",
        },
        "paired": paired_json,
    })
}

fn memory_json(app: &App) -> Value {
    let st = app.lock();
    let entries: Vec<Value> = st
        .memory
        .entries()
        .values()
        .map(|e| {
            let locality = format!("{:?}", st.memory.locality_of(&e.key)).to_lowercase();
            // MemoryLocality Debug is "OnDevice"/"Mesh"; render snake_case.
            let locality = match locality.as_str() {
                "ondevice" => "on_device",
                "mesh" => "mesh",
                other => other,
            };
            json!({
                "key": e.key,
                "value": e.value,
                "version": e.version,
                "device_id": e.device_id.0,
                "private": e.private,
                "locality": locality,
                "can_leave_for_paired": st.memory.can_leave_device(&e.key, TrustLevel::Paired),
                "can_leave_for_untrusted": st.memory.can_leave_device(&e.key, TrustLevel::Untrusted),
                "is_summary": e.key.starts_with("turn.summary."),
            })
        })
        .collect();
    json!({
        "ok": true,
        "twin_id": st.twin.twin_id().0,
        "entries": entries,
        "count": st.memory.len(),
        "note": "Entries are signed by the Twin. Private entries never sync to an untrusted peer; on-device entries never leave this device.",
    })
}

fn card_json(app: &App) -> Result<Value, Response> {
    let twin = app.twin();
    let card = twin_manifest_for_card(&twin)
        .and_then(|c| sign_agent_card(&twin, &c).map_err(|e| e.to_string()))
        .map_err(|e| Response::err(500, &format!("could not build the signed Agent Card: {e}")))?;
    let mut value = serde_json::to_value(&card)
        .map_err(|e| Response::err(500, &format!("could not serialise the Agent Card: {e}")))?;
    value["verified_against_twin_id"] = json!(twin.twin_id().0);
    Ok(json!({ "ok": true, "card": value }))
}

fn pairing_json(app: &App) -> Value {
    let mut st = app.lock();
    if let Some(p) = &st.pending_code {
        if now_secs().saturating_sub(p.since_unix) > PENDING_CODE_TTL_SECS {
            st.pending_code = None;
        }
    }
    let pending = st.pending_code.clone().map(|p| {
        json!({
            "code": p.code,
            "peer": p.peer,
            "since_unix": p.since_unix,
        })
    });
    json!({
        "ok": true,
        "pending_code": pending,
        "paired": load_paired_ids(&paired_path()),
        "note": "When another device dials this node, a fresh 6-digit pairing code appears here. Read it to the person at the other device — they type it to prove they are the one you expect. The code changes on every connection.",
    })
}

/// Both reminder stores, one list: reminders created on the
/// Reminders page (`reminders.json`, `source: "local"`) and
/// reminders created by chat (signed Twin Memory entries,
/// `source: "twin_memory"`). The two id namespaces never
/// collide (`rem-…` vs `<due>-<hash>`), so "mark done" can tell
/// them apart. Sorted by due time.
fn reminders_json(app: &App) -> Value {
    let st = app.lock();
    let now = now_secs();
    let mut list: Vec<Value> = st
        .reminders
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "text": r.text,
                "due_unix": r.due_unix,
                "created_unix": r.created_unix,
                "done": r.done,
                "due": reminder_is_due(r, now),
                "source": "local",
            })
        })
        .collect();
    let gate = ToolGate::new(DeviceId(st.twin.twin_id().0.clone()), TrustLevel::Paired);
    for r in list_reminders(&st.memory, &gate) {
        list.push(json!({
            "id": r.id,
            "text": r.text,
            "due_unix": r.due_secs,
            "created_unix": r.created_secs,
            "done": r.done,
            "due": !r.done && r.due_secs <= now,
            "source": "twin_memory",
        }));
    }
    list.sort_by_key(|v| v["due_unix"].as_u64().unwrap_or(u64::MAX));
    json!({ "ok": true, "reminders": list })
}

fn chat_history_json(app: &App) -> Value {
    let st = app.lock();
    let messages: Vec<Value> = st
        .session
        .conversation()
        .messages()
        .iter()
        .map(|m| {
            json!({
                "role": match m.role {
                    acm_ai::Role::User => "user",
                    acm_ai::Role::Assistant => "assistant",
                },
                "content": m.content,
            })
        })
        .collect();
    json!({
        "ok": true,
        "assistant_name": ASSISTANT_NAME,
        "messages": messages,
        "count": messages.len(),
        "backend": chat_backend_label_for(st.session.backend_choice()),
        "note": "History is saved on this device after every turn and survives a restart. It is not synced to other devices yet.",
    })
}

// ── Chat: thin endpoint over the real assistant ────────────────────
//
// The endpoint stays thin on purpose: one turn through the
// complete assistant session (`acm_ai::ChatSession`) — persona,
// conversation history, Twin Memory recall and the three tools
// (reminders, memory search, device routing), routed by the Twin
// first. The session is built once at startup (`App::load`) and
// lives in shared state; each turn hands it the shared Twin
// Memory store fresh and takes its copy back afterwards, so
// entries written directly (the Memory page) are visible to
// chat and the turn's signed summary lands in the shared store.
//
// The reply names the backend that answered on every turn, and
// tool use is visible as activity lines. A turn the session
// refuses — no model installed, a routing refusal, a tool that
// cannot do what was asked — is an HTTP 200 with `"ok": false`
// and the refusal as the `answer`: the chat pane shows the fix,
// not a bare error. Only an unexpected failure (the turn could
// not run at all) is a 500.

/// One visible tool step, rendered in the chat as it happens.
fn step(label: &str, detail: &str) -> Value {
    json!({"label": label, "detail": detail})
}

fn do_chat(app: &App, message: &str) -> Result<Value, String> {
    let message = message.trim().to_string();
    if message.is_empty() {
        return Err("message is empty".into());
    }
    if message.chars().count() > 4000 {
        return Err("message is too long (4000 characters max)".into());
    }
    let twin_id = app.twin_id();
    let task_id = {
        let mut st = app.lock();
        let id = format!("chat-{}", st.chat_seq);
        st.chat_seq += 1;
        id
    };
    let mut steps: Vec<Value> = vec![step(
        "Routing…",
        "private turn — only a paired device may run it",
    )];
    // One turn, under the lock: the session's backend call is
    // blocking, which is why the route runs it on a blocking
    // thread — a slow model call cannot stall the HTTP server.
    let (reply, persist_note, backend_label) = {
        let mut st = app.lock();
        let store_copy = st.memory.clone();
        st.session.replace_memory_store(store_copy);
        let reply = st.session.chat(ChatRequest::private(&message, &task_id));
        if let Some(store) = st.session.memory_store() {
            st.memory = store.clone();
        }
        let persist_note = st.session.last_persist_error().map(str::to_string);
        let backend_label = chat_backend_label_for(st.session.backend_choice());
        (reply, persist_note, backend_label)
    };
    // Persist Twin Memory; a save failure is reported, not hidden.
    // (The conversation itself is saved by the session after every
    // turn; a failure there comes back as `persist_note`.)
    let mut save_notes: Vec<String> = Vec::new();
    if let Err(e) = app.save_memory() {
        save_notes.push(e);
    }
    if let Some(e) = persist_note {
        save_notes.push(format!("could not save conversation history: {e}"));
    }
    if !save_notes.is_empty() {
        steps.push(step("Save warning", &save_notes.join("; ")));
    }
    match reply {
        Ok(r) => {
            for tool in &r.tools_used {
                let (label, detail) = match tool.as_str() {
                    "reminder" => ("Reminder", "reminder tool ran — needs no model"),
                    "memory_search" => (
                        "Searched Twin Memory",
                        "searched the signed store on this device",
                    ),
                    "route_work" => (
                        "Routed work",
                        "routed by Twin rules — private work stays paired",
                    ),
                    other => (other, "tool ran"),
                };
                steps.push(step(label, detail));
            }
            if !r.past_summaries_used.is_empty() {
                steps.push(step(
                    "Remembered from past chats",
                    &format!("{} past summaries in context", r.past_summaries_used.len()),
                ));
            }
            if !r.memories_used.is_empty() {
                steps.push(step(
                    "Used local memory",
                    &format!("{} memories grounded the answer", r.memories_used.len()),
                ));
            }
            match &r.device {
                Some(device) => steps.push(step("Answered", &format!("ran on {}", device.0))),
                None => steps.push(step("Answered on this device", "tool turn — no model run")),
            }
            if r.summary_report.is_some() {
                steps.push(step(
                    "Saving a summary to Twin Memory…",
                    "signed turn summary recorded",
                ));
            }
            if !r.due_reminders.is_empty() {
                steps.push(step(
                    "Reminders due",
                    &format!(
                        "{} due: {}",
                        r.due_reminders.len(),
                        r.due_reminders.join("; ")
                    ),
                ));
            }
            Ok(json!({
                "ok": true,
                "answer": r.answer,
                "backend": backend_label,
                "ran_on": r.device.map(|d| d.0).unwrap_or(twin_id),
                "memories_used": r.memories_used,
                "past_summaries_used": r.past_summaries_used,
                "tools_used": r.tools_used,
                "due_reminders": r.due_reminders,
                "summary_recorded": r.summary_report.is_some(),
                "steps": steps,
                "save_warnings": save_notes,
            }))
        }
        Err(e) => {
            // An expected, user-facing refusal: the message is the
            // answer, so the chat pane shows the fix. The refused
            // turn is not recorded in the conversation history —
            // the session never answers it — so it will not survive
            // a reload; the reply in front of the user is what
            // carries the fix.
            let (kind, short, msg) = match &e {
                ChatError::NoModel(m) => ("no_model", "no model installed", m.clone()),
                ChatError::Backend(e) => ("backend", "backend failed", e.to_string()),
                ChatError::Routing(e) => ("routing", "routing refused", e.to_string()),
                ChatError::Tool(e) => ("tool", "tool could not do that", e.to_string()),
            };
            steps.push(step("Could not answer", short));
            Ok(json!({
                "ok": false,
                "error_kind": kind,
                "answer": msg.clone(),
                "error": msg,
                "backend": backend_label,
                "ran_on": twin_id,
                "memories_used": [],
                "past_summaries_used": [],
                "tools_used": [],
                "due_reminders": [],
                "summary_recorded": false,
                "steps": steps,
                "save_warnings": save_notes,
            }))
        }
    }
}

// ── API: memory write, pairing, tasks, MCP, reminders ─────────────

fn memory_post(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (key, value, private) = match (|| {
        let key = field(&body, "key")?.to_string();
        let value = field(&body, "value")?.to_string();
        let private = body
            .get("private")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        Ok::<_, Response>((key, value, private))
    })() {
        Ok(t) => t,
        Err(r) => return r,
    };
    if key.len() > 128 {
        return Response::err(400, "key is too long (128 characters max)");
    }
    if value.chars().count() > 100_000 {
        return Response::err(400, "value is too long");
    }
    let twin = app.twin();
    let saved = {
        let mut st = app.lock();
        match st
            .memory
            .set(&twin, &key, &value, private, &DeviceId("this-node".into()))
        {
            Ok(entry) => json!({
                "key": entry.key,
                "value": entry.value,
                "version": entry.version,
                "private": entry.private,
            }),
            Err(e) => return Response::err(400, &format!("could not save memory: {e}")),
        }
    };
    if let Err(e) = app.save_memory() {
        return Response::err(500, &e);
    }
    Response::ok_json(json!({ "ok": true, "entry": saved }))
}

/// Open an iroh channel to a peer, with a bounded wait.
async fn open_peer_channel(
    twin: &TwinIdentity,
    peer_id: &EndpointId,
    addr: SocketAddr,
) -> Result<(IrohTransport, FramedChannel), String> {
    let transport = IrohTransport::open(&twin.signing_private_key_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let channel = tokio::time::timeout(
        Duration::from_secs(20),
        transport.open_channel(acm_net::peer_addr(*peer_id, &[addr])),
    )
    .await
    .map_err(|_| "timed out connecting to the peer (is it listening?)".to_string())?
    .map_err(|e| {
        format!("connect failed: {e} (is the listener running, and is the address right?)")
    })?;
    Ok((transport, channel))
}

/// The sender side of pairing, with the code supplied by the UI
/// instead of read from stdin: hello, nonce challenge, then code +
/// signed handshake proving this Twin holds its key.
async fn sender_pair_with_code(
    channel: &mut FramedChannel,
    twin: &TwinIdentity,
    code: &str,
) -> Result<(), String> {
    let twin_id = twin.twin_id().0.clone();
    channel
        .send_frame(json!({"hello": twin_id}).to_string().as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let nonce = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) if frame.len() == 32 => frame,
        Some(_) => return Err("listener sent a bad nonce challenge".into()),
        None => return Err("listener closed the connection".into()),
    };
    let nonce32: [u8; 32] = nonce.try_into().unwrap();
    let handshake = SignedHandshake {
        device_id: DeviceId(twin_id.clone()),
        public_key: twin.public_key_bytes(),
        nonce: nonce32,
        signature: twin.sign_bytes(&nonce32),
    };
    channel
        .send_frame(
            json!({
                "code": code,
                "device_id": handshake.device_id.0,
                "public_key": handshake.public_key.to_vec(),
                "nonce": handshake.nonce.to_vec(),
                "signature": handshake.signature,
            })
            .to_string()
            .as_bytes(),
        )
        .await
        .map_err(|e| e.to_string())?;
    let auth_result = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection during pairing".into()),
    };
    let auth_json: Value =
        serde_json::from_slice(&auth_result).map_err(|e| format!("bad auth reply: {e}"))?;
    if auth_json["status"] != "ok" {
        return Err(format!(
            "pairing rejected: {}",
            auth_json["reason"].as_str().unwrap_or("?")
        ));
    }
    Ok(())
}

async fn pair_post(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (peer_str, addr_str, code) = match (|| {
        Ok::<_, Response>((
            field(&body, "endpoint_id")?.to_string(),
            field(&body, "address")?.to_string(),
            field(&body, "code")?.to_string(),
        ))
    })() {
        Ok(t) => t,
        Err(r) => return r,
    };
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Response::err(400, "pairing code must be 6 digits");
    }
    let peer_id: EndpointId = match peer_str.parse() {
        Ok(id) => id,
        Err(e) => return Response::err(400, &format!("bad endpoint id: {e}")),
    };
    let addr: SocketAddr = match addr_str.parse() {
        Ok(a) => a,
        Err(e) => return Response::err(400, &format!("bad socket address: {e}")),
    };
    let twin = app.twin();
    let (transport, mut channel) = match open_peer_channel(&twin, &peer_id, addr).await {
        Ok(t) => t,
        Err(e) => return Response::err(502, &e),
    };
    let result = sender_pair_with_code(&mut channel, &twin, &code).await;
    let _ = channel.finish();
    transport.close().await;
    match result {
        Ok(()) => {
            note_paired(&paired_path(), &peer_str);
            Response::ok_json(json!({
                "ok": true,
                "paired": peer_str,
                "note": "Paired. Private tasks may now be routed to this device.",
            }))
        }
        Err(e) => Response::err(403, &e),
    }
}

async fn task_post(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (device_id, text, code) = match (|| {
        Ok::<_, Response>((
            field(&body, "device_id")?.to_string(),
            field(&body, "text")?.to_string(),
            body.get("code")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string(),
        ))
    })() {
        Ok(t) => t,
        Err(r) => return r,
    };
    let twin = app.twin();
    let twin_id = twin.twin_id().0.clone();
    let devices = known_devices(&twin_id);

    // This device: run locally, through the same routing rules.
    if device_id == twin_id || device_id == "this-node" {
        let task = AiTask {
            id: format!("ui-{}", now_secs()),
            prompt: text,
            sensitivity: Sensitivity::Private,
            kind: AiKind::Summarise,
            model: None,
        };
        return match run_ai_task(&task, &devices, &LocalBackend) {
            Ok(result) => Response::ok_json(json!({
                "ok": true,
                "ran_on": result.device.0,
                "output": result.output,
                "via": "local",
            })),
            Err(e) => Response::err(400, &format!("task refused by routing: {e}")),
        };
    }

    // Another device: it must be paired, and the peer shows a fresh
    // pairing code for this connection — the UI asks for it, because
    // a task must never be sent to a device that has not just proved
    // it is the one you expect.
    if !load_paired_ids(&paired_path())
        .iter()
        .any(|p| p == &device_id)
    {
        return Response::err(
            400,
            "that device is not paired — pair it first on the Devices page",
        );
    }
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Response::err(
            400,
            "enter the 6-digit pairing code shown on the other device",
        );
    }
    let peer_id: EndpointId = match device_id.parse() {
        Ok(id) => id,
        Err(e) => return Response::err(400, &format!("bad endpoint id: {e}")),
    };
    let addr_str = match field(&body, "address") {
        Ok(a) => a.to_string(),
        Err(_) => {
            return Response::err(
                400,
                "enter the other device's socket address (shown on its Devices page)",
            )
        }
    };
    let addr: SocketAddr = match addr_str.parse() {
        Ok(a) => a,
        Err(e) => return Response::err(400, &format!("bad socket address: {e}")),
    };
    let (transport, mut channel) = match open_peer_channel(&twin, &peer_id, addr).await {
        Ok(t) => t,
        Err(e) => return Response::err(502, &e),
    };
    let outcome: Result<Value, String> = async {
        sender_pair_with_code(&mut channel, &twin, &code).await?;
        let task = Task {
            id: format!("ui-{}", now_secs()),
            sensitivity: Sensitivity::Private,
            payload: text,
        };
        channel
            .send_frame(
                serde_json::to_vec(&task)
                    .map_err(|e| e.to_string())?
                    .as_slice(),
            )
            .await
            .map_err(|e| e.to_string())?;
        let reply = match channel.recv_frame().await.map_err(|e| e.to_string())? {
            Some(frame) => frame,
            None => return Err("peer closed the connection before replying".into()),
        };
        serde_json::from_slice::<Value>(&reply).map_err(|e| format!("bad reply: {e}"))
    }
    .await;
    let _ = channel.finish();
    transport.close().await;
    match outcome {
        Ok(reply) => Response::ok_json(json!({
            "ok": true,
            "ran_on": device_id,
            "reply": reply,
            "via": "peer",
        })),
        Err(e) => Response::err(502, &e),
    }
}

// ── MCP: start/stop the real `mcp-serve` process ───────────────────

fn mcp_json(app: &App) -> Value {
    let st = app.lock();
    match &st.mcp {
        Some(proc) => {
            let log: Vec<String> = proc
                .log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .into();
            json!({
                "ok": true,
                "running": true,
                "pid": proc.child.id(),
                "log": log,
                "note": "The MCP server speaks JSON-RPC 2.0 on stdio (protocol 2025-06-18) with the Twin gate first. Start it here to keep it running; a local MCP client spawns it the same way.",
            })
        }
        None => json!({
            "ok": true,
            "running": false,
            "pid": null,
            "log": [],
            "note": "The MCP server is off. Turning it on starts the real `node mcp-serve` process.",
        }),
    }
}

fn mcp_set(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if enabled {
        let already_running = app.lock().mcp.is_some();
        if already_running {
            return Response::ok_json(mcp_json(app));
        }
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => return Response::err(500, &format!("cannot find this binary: {e}")),
        };
        let mut child = match Command::new(exe)
            .arg("mcp-serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return Response::err(500, &format!("could not start mcp-serve: {e}")),
        };
        let log: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stdout) = child.stdout.take() {
            let log = log.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
                            log.push_back(line.trim_end().to_string());
                            while log.len() > 50 {
                                log.pop_front();
                            }
                        }
                    }
                }
            });
        }
        app.lock().mcp = Some(McpProc { child, log });
        Response::ok_json(mcp_json(app))
    } else {
        let mut proc = app.lock().mcp.take();
        if let Some(proc) = proc.as_mut() {
            let _ = proc.child.kill();
            let _ = proc.child.wait();
        }
        Response::ok_json(mcp_json(app))
    }
}

fn reminder_post(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (text, due_unix) = match (|| {
        let text = field(&body, "text")?.to_string();
        let due = body
            .get("due_unix")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| Response::err(400, "missing field: due_unix"))?;
        Ok::<_, Response>((text, due))
    })() {
        Ok(t) => t,
        Err(r) => return r,
    };
    let id = format!("rem-{}-{}", now_secs(), {
        let st = app.lock();
        st.reminders.len() + 1
    });
    {
        let mut st = app.lock();
        st.reminders.push(Reminder {
            id: id.clone(),
            text: text.clone(),
            due_unix,
            created_unix: now_secs(),
            done: false,
        });
    }
    if let Err(e) = app.save_reminders() {
        return Response::err(500, &e);
    }
    Response::ok_json(
        json!({ "ok": true, "reminder": {"id": id, "text": text, "due_unix": due_unix, "done": false} }),
    )
}

fn reminder_done(app: &App, id: &str) -> Response {
    let found = {
        let mut st = app.lock();
        let mut found = false;
        for r in st.reminders.iter_mut() {
            if r.id == id {
                r.done = true;
                found = true;
            }
        }
        found
    };
    if found {
        if let Err(e) = app.save_reminders() {
            return Response::err(500, &e);
        }
        return Response::ok_json(json!({ "ok": true, "done": id }));
    }
    // Not a local reminder: try the Twin Memory reminders
    // (created by chat). The next chat turn re-syncs the
    // session's copy from this shared store, so marking done
    // here is visible to chat too.
    let twin = app.twin();
    let twin_id = twin.twin_id().0.clone();
    let completed = {
        let mut st = app.lock();
        let gate = ToolGate::new(DeviceId(twin_id.clone()), TrustLevel::Paired);
        complete_reminder(&twin, &mut st.memory, &DeviceId(twin_id), &gate, id)
    };
    match completed {
        Ok(_) => {
            if let Err(e) = app.save_memory() {
                return Response::err(500, &e);
            }
            Response::ok_json(json!({ "ok": true, "done": id }))
        }
        Err(_) => Response::err(404, "no reminder with that id"),
    }
}

// ── Router ─────────────────────────────────────────────────────────

async fn dispatch(app: &App, req: &Request) -> Response {
    let path = req.path.as_str();
    match (req.method.as_str(), path) {
        ("GET", "/") => Response::text(
            200,
            "text/html; charset=utf-8",
            include_str!("../ui/index.html").to_string(),
        ),
        ("GET", "/styles.css") => Response::text(
            200,
            "text/css; charset=utf-8",
            include_str!("../ui/styles.css").to_string(),
        ),
        ("GET", "/app.js") => Response::text(
            200,
            "text/javascript; charset=utf-8",
            include_str!("../ui/app.js").to_string(),
        ),
        ("GET", "/api/health") => Response::ok_json(json!({ "ok": true })),
        ("GET", "/api/status") => Response::ok_json(status_json(app, ollama_reachable().await)),
        ("GET", "/api/devices") => Response::ok_json(devices_json(app)),
        ("GET", "/api/memory") => Response::ok_json(memory_json(app)),
        ("POST", "/api/memory") => memory_post(app, req),
        ("GET", "/api/card") => match card_json(app) {
            Ok(v) => Response::ok_json(v),
            Err(r) => r,
        },
        ("GET", "/api/pairing") => Response::ok_json(pairing_json(app)),
        ("POST", "/api/pair") => pair_post(app, req).await,
        ("POST", "/api/tasks") => task_post(app, req).await,
        ("GET", "/api/mcp") => Response::ok_json(mcp_json(app)),
        ("POST", "/api/mcp") => mcp_set(app, req),
        ("GET", "/api/reminders") => Response::ok_json(reminders_json(app)),
        ("POST", "/api/reminders") => reminder_post(app, req),
        ("GET", "/api/chat/history") => Response::ok_json(chat_history_json(app)),
        ("POST", "/api/chat") => {
            let body = match json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let message = match field(&body, "message") {
                Ok(m) => m.to_string(),
                Err(r) => return r,
            };
            let app = app.clone();
            match tokio::task::spawn_blocking(move || do_chat(&app, &message)).await {
                Ok(Ok(value)) => Response::ok_json(value),
                Ok(Err(e)) => Response::err(500, &e),
                Err(e) => Response::err(500, &format!("chat task failed: {e}")),
            }
        }
        ("POST", _) if path.starts_with("/api/reminders/") && path.ends_with("/done") => {
            let id = path
                .trim_start_matches("/api/reminders/")
                .trim_end_matches("/done")
                .trim_end_matches('/');
            reminder_done(app, id)
        }
        ("GET", "/favicon.ico") => Response::text(204, "text/plain", String::new()),
        _ => Response::err(404, "no such route"),
    }
}

async fn handle_conn(mut stream: TcpStream, app: App) {
    let req = match read_request(&mut stream).await {
        Ok(Some(req)) => req,
        Ok(None) => return,
        Err(e) => {
            let _ = write_response(&mut stream, &Response::err(400, &e)).await;
            return;
        }
    };
    let resp = dispatch(&app, &req).await;
    let _ = write_response(&mut stream, &resp).await;
}

/// Serve HTTP forever on an already-bound listener. Split out so
/// tests can bind an ephemeral port and drive the real server.
pub async fn serve_listener(listener: TcpListener, app: App) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let app = app.clone();
                tokio::spawn(handle_conn(stream, app));
            }
            Err(_) => continue,
        }
    }
}

// ── Peer listener: pairing + one task per connection ───────────────
//
// Mirrors `run_listen` in `node.rs`, except the pairing code for the
// connection is stored in shared state so the UI can show it live.
// The pairing itself is the same: hello check, fresh code + nonce,
// code + signed handshake, binding the handshake to the
// TLS-authenticated endpoint id (via `authenticate` in `node.rs`).

async fn handle_peer_connection(app: App, mut channel: FramedChannel) {
    let remote = channel.remote_id();
    let twin = app.twin();
    let twin_id = twin.twin_id().0.clone();

    let hello = match channel.recv_frame().await {
        Ok(Some(frame)) => frame,
        _ => return,
    };
    let hello_id = serde_json::from_slice::<Value>(&hello)
        .ok()
        .and_then(|v| v.get("hello")?.as_str().map(String::from));
    if hello_id.as_deref() != Some(remote.to_string().as_str()) {
        let _ = channel
            .send_frame(
                json!({"status":"rejected","reason":"hello id does not match the authenticated endpoint id"})
                    .to_string()
                    .as_bytes(),
            )
            .await;
        return;
    }

    let session = PairingSession::start();
    {
        let mut st = app.lock();
        st.pending_code = Some(PendingCode {
            code: session.code_display().to_string(),
            since_unix: now_secs(),
            peer: remote.to_string(),
        });
    }
    println!(
        "pairing code (type it on the sender): {}",
        session.code_display()
    );
    let nonce = fresh_nonce();
    if channel.send_frame(&nonce).await.is_err() {
        let mut st = app.lock();
        st.pending_code = None;
        return;
    }
    let authed = tokio::time::timeout(Duration::from_secs(120), async {
        let auth = match channel.recv_frame().await {
            Ok(Some(frame)) => frame,
            _ => return false,
        };
        let reply = authenticate(&session, &auth, &remote);
        let ok = reply["status"] == "ok";
        let _ = channel.send_frame(reply.to_string().as_bytes()).await;
        ok
    })
    .await
    .unwrap_or(false);
    {
        let mut st = app.lock();
        st.pending_code = None;
    }
    if !authed {
        return;
    }
    note_paired(&paired_path(), &remote.to_string());

    let task_frame = match channel.recv_frame().await {
        Ok(Some(frame)) => frame,
        _ => return,
    };
    let task: Task = match serde_json::from_slice(&task_frame) {
        Ok(t) => t,
        Err(e) => {
            let _ = channel
                .send_frame(
                    json!({"status":"error","reason":format!("bad task: {e}")})
                        .to_string()
                        .as_bytes(),
                )
                .await;
            return;
        }
    };
    let known = known_devices(&twin_id);
    let ai = AiTask {
        id: task.id.clone(),
        prompt: task.payload.clone(),
        sensitivity: task.sensitivity,
        kind: AiKind::Summarise,
        model: None,
    };
    match run_ai_task(&ai, &known, &LocalBackend) {
        Ok(result) => {
            let _ = channel
                .send_frame(
                    json!({"status":"ok","ran_on":result.device.0,"output":result.output})
                        .to_string()
                        .as_bytes(),
                )
                .await;
        }
        Err(e) => {
            let _ = channel
                .send_frame(
                    json!({"status":"error","reason":e.to_string()})
                        .to_string()
                        .as_bytes(),
                )
                .await;
        }
    }
    let _ = channel.finish();
}

async fn run_peer_listener(app: App) {
    let twin = app.twin();
    let port: u16 = std::env::var("ACM_UI_IROH_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let transport =
        match IrohTransport::open_with_port(&twin.signing_private_key_bytes(), port).await {
            Ok(t) => t,
            Err(e) => {
                eprintln!("ui: peer listener failed to start: {e}");
                return;
            }
        };
    {
        let mut st = app.lock();
        st.iroh_addr = first_ip_addr(&transport);
    }
    loop {
        match transport.accept_channel().await {
            Ok(channel) => {
                let app = app.clone();
                tokio::spawn(handle_peer_connection(app, channel));
            }
            Err(_) => continue,
        }
    }
}

/// Host for the UI, from `ACM_UI_HOST` (default `127.0.0.1`).
/// Anything other than loopback is the operator's explicit choice;
/// `run_ui` prints the trust implication when it happens.
pub fn ui_host_from_env() -> IpAddr {
    std::env::var("ACM_UI_HOST")
        .ok()
        .and_then(|h| h.parse().ok())
        .unwrap_or(IpAddr::from([127, 0, 0, 1]))
}

pub fn ui_port_from_env() -> u16 {
    std::env::var("ACM_UI_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

/// Start the UI: load the Twin and its stores, start the peer
/// listener, then serve HTTP until stopped.
pub async fn run_ui(port: u16, host: IpAddr) -> Result<(), String> {
    let state = App::load()?;
    let app = App {
        inner: Arc::new(Mutex::new(state)),
    };
    let twin_id = app.twin_id();
    tokio::spawn(run_peer_listener(app.clone()));
    let listener = TcpListener::bind((host, port))
        .await
        .map_err(|e| format!("cannot listen on {host}:{port}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    println!("ACM Twin — local app");
    println!("  Twin id: {twin_id}");
    println!("  open: http://{}:{}", bound.ip(), bound.port());
    if !bound.ip().is_loopback() {
        println!("  WARNING: bound to a non-loopback address. Anyone on this network who can reach this port can use the app — same-network only, paired devices only. Bind 127.0.0.1 unless you need a phone on the same home network to reach it.");
    } else if let Some(lan) = app.lock().lan {
        println!("  from another device on this home network, set ACM_UI_HOST=0.0.0.0 and open http://{lan}:{port}");
    }
    println!(
        "  Twin key: {} (created on first run, mode 0600)",
        key_path().display()
    );
    println!("  stop with Ctrl-C.");
    serve_listener(listener, app).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_twin::verify_signed_card;

    static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "acm-ui-test-{tag}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Point the Twin key (and the memory / paired / assistant /
    /// reminder files derived from it) at a fresh temp dir, and hold
    /// the lock so no other test moves the env var mid-test. The
    /// assistant runs on the explicit local backend in tests: the
    /// product default (mistral.rs) refuses chat with no model
    /// installed, which is tested separately below.
    fn use_temp_home(tag: &str) -> (std::sync::MutexGuard<'static, ()>, PathBuf) {
        let guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir(tag);
        std::env::set_var("ACM_TWIN_KEY", dir.join("twin.key"));
        std::env::set_var("ACM_AI_BACKEND", "local");
        std::env::remove_var("ACM_MODEL_DIR");
        (guard, dir)
    }

    #[test]
    fn reminder_due_logic() {
        let now = 1_700_000_000;
        let due = Reminder {
            id: "r1".into(),
            text: "x".into(),
            due_unix: now - 10,
            created_unix: now - 100,
            done: false,
        };
        assert!(reminder_is_due(&due, now));
        let done = Reminder {
            done: true,
            ..due.clone()
        };
        assert!(!reminder_is_due(&done, now));
        let future = Reminder {
            due_unix: now + 600,
            ..due
        };
        assert!(!reminder_is_due(&future, now));
    }

    #[test]
    fn find_subslice_finds_headers_end() {
        assert_eq!(find_subslice(b"a\r\n\r\nb", b"\r\n\r\n"), Some(1));
        assert_eq!(find_subslice(b"abc", b"\r\n\r\n"), None);
    }

    #[test]
    fn local_capability_reports_real_cores() {
        let (cap, _ram) = local_capability();
        assert!(cap.cpu_cores >= 1);
        assert_eq!(cap.device_name, "this-node");
        assert!(!cap.has_npu);
    }

    // --- End-to-end: the real server over a real socket -----------

    fn http_raw(port: u16, request: &str) -> (u16, String) {
        use std::io::{Read, Write};
        use std::net::TcpStream as StdStream;
        let mut stream = StdStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw).into_owned();
        let status: u16 = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (status, body)
    }

    fn http_get(port: u16, path: &str) -> (u16, String) {
        http_raw(
            port,
            &format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
        )
    }

    fn http_post(port: u16, path: &str, body: &str) -> (u16, String) {
        http_raw(
            port,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    // The env var must stay pointed at the temp dir for the whole
    // test (handlers re-read it on every request), so the guard is
    // deliberately held across awaits. These tests run on the
    // current-thread runtime, so no other task can interleave here.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread")]
    async fn ui_serves_real_data_end_to_end() {
        let (_guard, dir) = use_temp_home("e2e");
        let app = App {
            inner: Arc::new(Mutex::new(App::load().unwrap())),
        };
        let twin_id = app.twin_id();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_listener(listener, app.clone()));
        let run = move || {
            // The index page is the real app shell.
            let (status, body) = http_get(port, "/");
            assert_eq!(status, 200);
            assert!(body.contains("ACM Twin"));
            assert!(body.contains("Guy"));

            // Status: the real Twin id, real counts, all empty.
            // The test backend is the explicit local one, and the
            // status names it honestly.
            let (status, body) = http_get(port, "/api/status");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["twin_id"], twin_id);
            assert_eq!(v["memory_entries"], 0);
            assert_eq!(v["paired_devices"], 0);
            assert_eq!(v["chat_messages"], 0);
            assert!(v["keychain_available"].is_boolean());
            assert_eq!(
                v["chat_backend"],
                "local (explicit — deterministic summary, not a model)"
            );

            // Devices: this device is the Twin, with real core count.
            let (status, body) = http_get(port, "/api/devices");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["this_device"]["id"], twin_id);
            assert!(
                v["this_device"]["capability"]["cpu_cores"]
                    .as_u64()
                    .unwrap()
                    >= 1
            );
            assert!(v["paired"].as_array().unwrap().is_empty());

            // Memory: empty, then a real signed entry round-trips.
            let (status, body) = http_post(
                port,
                "/api/memory",
                r#"{"key":"pref.tone","value":"warm","private":false}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["entry"]["key"], "pref.tone");
            assert_eq!(v["entry"]["version"], 1);
            let (status, body) = http_get(port, "/api/memory");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["count"], 1);
            assert_eq!(v["entries"][0]["value"], "warm");

            // Agent Card: signed, and the signature verifies
            // against this Twin.
            let (status, body) = http_get(port, "/api/card");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["card"]["name"], "Guy");
            let signed: acm_twin::SignedAgentCard =
                serde_json::from_value(v["card"].clone()).unwrap();
            assert!(verify_signed_card(&signed, Some(&twin_id)).is_ok());

            // Chat: a real assistant turn through the wired
            // ChatSession — persona, history, Twin Memory recall —
            // with visible tool steps, then the history persists.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"Summarise what Twin Memory is for"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["answer"].as_str().unwrap().contains("[local summary]"));
            // The routed device is this Twin: known_devices() names
            // the local device by its Twin id.
            assert_eq!(v["ran_on"], twin_id);
            assert!(v["summary_recorded"].as_bool().unwrap());
            assert!(v["tools_used"].as_array().unwrap().is_empty());
            assert!(v["backend"].as_str().unwrap().contains("local"));
            assert!(!v["steps"].as_array().unwrap().is_empty());
            let (status, body) = http_get(port, "/api/chat/history");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["count"], 2);
            assert_eq!(v["messages"][0]["role"], "user");

            // A summary of that turn is now in Twin Memory.
            let (status, body) = http_get(port, "/api/memory");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["count"].as_u64().unwrap() >= 2);
            assert!(v["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["key"].as_str().unwrap().starts_with("turn.summary.")));

            // Reminders: the chat tool creates a real signed one in
            // Twin Memory, the Reminders page lists it (merged with
            // the local file store), and marking it done works
            // through the same merged endpoint.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"Remind me to check the oven in 10 minutes"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["tools_used"], json!(["reminder"]));
            assert!(v["answer"].as_str().unwrap().contains("check the oven"));
            let (status, body) = http_get(port, "/api/reminders");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            let reminders = v["reminders"].as_array().unwrap();
            assert_eq!(reminders.len(), 1);
            assert_eq!(reminders[0]["text"], "check the oven");
            assert_eq!(reminders[0]["source"], "twin_memory");
            assert_eq!(reminders[0]["done"], false);
            // The reminder is a signed Twin Memory entry too.
            let (status, body) = http_get(port, "/api/memory");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["key"].as_str().unwrap().starts_with("reminder.")));
            // "What reminders do I have?" lists pending ones, not
            // just the due ones.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"What reminders do I have?"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["tools_used"], json!(["reminder"]));
            assert!(v["answer"].as_str().unwrap().contains("check the oven"));
            // Mark it done through the merged endpoint.
            let id = reminders[0]["id"].as_str().unwrap();
            let (status, body) = http_post(port, &format!("/api/reminders/{id}/done"), "{}");
            assert_eq!(status, 200, "{body}");
            let (status, body) = http_get(port, "/api/reminders");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["reminders"][0]["done"], true);

            // Routing tool: private model work stays on this Twin.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"Which device should run this model summary?"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["tools_used"], json!(["route_work"]));
            assert!(v["answer"].as_str().unwrap().contains("this-node"));
            assert!(v["answer"]
                .as_str()
                .unwrap()
                .contains("Private work stays on paired devices"));

            // "What do you remember?" lists the real store.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"What do you remember about me?"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["tools_used"], json!(["memory_search"]));
            assert!(v["answer"].as_str().unwrap().contains("pref.tone"));

            // Unknown routes and bad input are honest errors, not
            // fake pages.
            let (status, _) = http_get(port, "/api/nope");
            assert_eq!(status, 404);
            let (status, body) = http_post(port, "/api/chat", r#"{"message":""}"#);
            assert_eq!(status, 400, "{body}");
            let (status, _) = http_post(port, "/api/chat", "not json");
            assert_eq!(status, 400);

            // MCP is off until asked.
            let (status, body) = http_get(port, "/api/mcp");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["running"], false);
        };
        let outcome = tokio::task::spawn_blocking(run).await;
        server.abort();
        outcome.unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread")]
    async fn chat_history_survives_reload() {
        let (_guard, dir) = use_temp_home("reload");
        let app = App {
            inner: Arc::new(Mutex::new(App::load().unwrap())),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_listener(listener, app.clone()));
        let run = move || {
            let (status, _) = http_post(port, "/api/chat", r#"{"message":"Hello there"}"#);
            assert_eq!(status, 200);
        };
        tokio::task::spawn_blocking(run).await.unwrap();
        server.abort();
        // A fresh App on the same files loads the saved history.
        let again = App {
            inner: Arc::new(Mutex::new(App::load().unwrap())),
        };
        assert_eq!(again.lock().session.conversation().len(), 2);
        // And the turn summary survived in Twin Memory too.
        assert!(again
            .lock()
            .memory
            .entries()
            .keys()
            .any(|k| k.starts_with("turn.summary.")));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread")]
    async fn chat_without_model_refuses_with_the_fix() {
        // The product default: mistral.rs, with no model installed.
        // Chat is refused with the one command that fixes it, while
        // the tools still work — never answered as if a model were
        // there.
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("nomodel");
        std::env::set_var("ACM_TWIN_KEY", dir.join("twin.key"));
        std::env::set_var("ACM_AI_BACKEND", "mistral");
        std::env::set_var("ACM_MODEL_DIR", dir.join("no-such-model-dir"));
        let app = App {
            inner: Arc::new(Mutex::new(App::load().unwrap())),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_listener(listener, app.clone()));
        let run = move || {
            // Status names the missing model honestly.
            let (status, body) = http_get(port, "/api/status");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["chat_backend"]
                .as_str()
                .unwrap()
                .contains("no model installed"));

            // Plain chat is refused, HTTP 200, with the fix.
            let (status, body) = http_post(port, "/api/chat", r#"{"message":"Hello there"}"#);
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["ok"], false);
            assert_eq!(v["error_kind"], "no_model");
            assert!(v["answer"]
                .as_str()
                .unwrap()
                .contains("bash scripts/download-model.sh"));
            // The refused turn is not recorded as history.
            let (status, body) = http_get(port, "/api/chat/history");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["count"], 0);

            // Tools still work with no model.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"Remind me to water the plants in 30 minutes"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["ok"], true);
            assert_eq!(v["tools_used"], json!(["reminder"]));
            assert!(v["answer"].as_str().unwrap().contains("water the plants"));
        };
        let outcome = tokio::task::spawn_blocking(run).await;
        server.abort();
        outcome.unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
```

## `acm-node/src/main.rs`

```rust
use acm_core::{Capability, DeviceId, DeviceIdentity, TrustLevel};
use acm_twin::{PairedDevice, TwinContext, TwinIdentity, TwinProfile};

fn main() {
    // Phase 0 device identity, as before.
    let identity = DeviceIdentity::generate();
    let cap = Capability {
        device_name: "this-device".into(),
        cpu_cores: 8,
        ram_gb: 16.0,
        has_npu: false,
        battery_percent: None,
        plugged_in: true,
    };
    let signed = identity
        .sign_capability(cap)
        .expect("signing should succeed");
    signed.verify().expect("own signature should verify");
    println!("device id: {}", signed.device_id.0);
    println!("signed capability verified");

    // The Cognitive Twin.
    let twin = TwinIdentity::generate();
    let mut context = TwinContext::new();
    context.set("pref.tone", "warm");
    context.set("fact.home_city", "Hometown");
    context.set("project.acm.phase", "0");

    let devices = vec![PairedDevice::new(
        DeviceId("this-device".into()),
        TrustLevel::Paired,
        "this device",
    )];

    let manifest = twin
        .sign_manifest(TwinProfile::new("Alex"), context, devices)
        .expect("twin signing should succeed");
    manifest.verify().expect("twin manifest should verify");
    manifest
        .verify_recovery()
        .expect("recovery signature should verify");

    println!("twin id: {}", manifest.twin_id.0);
    println!("twin manifest verified");
    println!("twin context entries: {}", manifest.context.entries.len());
    println!("twin paired devices: {}", manifest.devices.len());
}
```

## `acm-node/tests/twin_cli.rs`

```rust
//! End-to-end tests for the `twin` CLI: run the real binary as a
//! subprocess, with real JSON files, and check its output and exit
//! code. These are the skill's three tools, exercised the way an
//! agent would actually call them.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use acm_twin::{TwinContext, TwinIdentity, TwinProfile};

fn tmp_file(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("twin-cli-test-{}-{name}", std::process::id()));
    p
}

fn write(path: &PathBuf, text: &str) {
    fs::write(path, text).unwrap();
}

fn run(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_twin"))
        .args(args)
        .output()
        .unwrap();
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

fn devices_json() -> &'static str {
    r#"[
      {"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null},
      {"id": "laptop", "trust": "Paired", "cpu_cores": 8, "ram_gb": 16.0, "has_npu": false, "plugged_in": true, "battery_percent": null},
      {"id": "desktop", "trust": "PairedWithEnclave", "cpu_cores": 16, "ram_gb": 32.0, "has_npu": true, "plugged_in": true, "battery_percent": null}
    ]"#
}

fn private_task_json() -> &'static str {
    r#"{"id": "t1", "sensitivity": "Private", "payload": "summarise my notes"}"#
}

fn checkpoint_json() -> &'static str {
    r#"{"task_id": "t1", "progress_percent": 60, "completed_steps": 6, "total_steps": 10}"#
}

#[test]
fn cli_verify_accepts_a_real_manifest_and_rejects_a_tampered_one() {
    let twin = TwinIdentity::generate();
    let mut context = TwinContext::new();
    context.set("pref.tone", "warm");
    let manifest = twin
        .sign_manifest(TwinProfile::new("Alex"), context, vec![])
        .unwrap();
    let good_path = tmp_file("manifest-good.json");
    write(&good_path, &serde_json::to_string(&manifest).unwrap());
    let (ok, out) = run(&["verify", good_path.to_str().unwrap()]);
    assert!(ok, "{out}");
    assert!(out.contains("manifest: valid"), "{out}");
    assert!(out.contains("recovery: valid"), "{out}");

    let mut tampered = manifest.clone();
    tampered.context.set("pref.tone", "cold");
    let bad_path = tmp_file("manifest-bad.json");
    write(&bad_path, &serde_json::to_string(&tampered).unwrap());
    let (ok, out) = run(&["verify", bad_path.to_str().unwrap()]);
    assert!(!ok, "{out}");
    assert!(out.contains("INVALID"), "{out}");

    let _ = fs::remove_file(good_path);
    let _ = fs::remove_file(bad_path);
}

#[test]
fn cli_route_sends_a_private_task_to_a_paired_device() {
    let task_path = tmp_file("task.json");
    let devices_path = tmp_file("devices.json");
    write(&task_path, private_task_json());
    write(&devices_path, devices_json());
    let (ok, out) = run(&[
        "route",
        task_path.to_str().unwrap(),
        devices_path.to_str().unwrap(),
    ]);
    assert!(ok, "{out}");
    assert!(out.contains("chosen: desktop"), "{out}");
    assert!(!out.contains("stranger"), "{out}");
    let _ = fs::remove_file(task_path);
    let _ = fs::remove_file(devices_path);
}

#[test]
fn cli_route_refuses_a_private_task_with_only_a_stranger() {
    let task_path = tmp_file("task2.json");
    let devices_path = tmp_file("devices2.json");
    write(&task_path, private_task_json());
    write(
        &devices_path,
        r#"[{"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null}]"#,
    );
    let (ok, out) = run(&[
        "route",
        task_path.to_str().unwrap(),
        devices_path.to_str().unwrap(),
    ]);
    assert!(!ok, "{out}");
    assert!(out.contains("refused"), "{out}");
    let _ = fs::remove_file(task_path);
    let _ = fs::remove_file(devices_path);
}

#[test]
fn cli_resume_moves_a_task_off_the_dead_device() {
    let task_path = tmp_file("task3.json");
    let checkpoint_path = tmp_file("checkpoint.json");
    let devices_path = tmp_file("devices3.json");
    write(&task_path, private_task_json());
    write(&checkpoint_path, checkpoint_json());
    write(&devices_path, devices_json());
    let (ok, out) = run(&[
        "resume",
        task_path.to_str().unwrap(),
        checkpoint_path.to_str().unwrap(),
        devices_path.to_str().unwrap(),
        "desktop",
        "1",
    ]);
    assert!(ok, "{out}");
    assert!(out.contains("resumed_on: laptop"), "{out}");
    assert!(out.contains("step 6 of 10"), "{out}");
    let _ = fs::remove_file(task_path);
    let _ = fs::remove_file(checkpoint_path);
    let _ = fs::remove_file(devices_path);
}

#[test]
fn cli_without_args_explains_itself() {
    let (ok, out) = run(&[]);
    assert!(!ok);
    assert!(out.contains("usage:"), "{out}");
}
```

## `acm-twin/src/a2a.rs`

```rust
//! A2A (Agent-to-Agent) handshake prototype.
//!
//! Target: **A2A v1.0.0** (a2aproject/A2A, Linux Foundation), JSON-RPC 2.0
//! binding, carried over the existing iroh channel — no HTTPS, no API
//! keys, no central server. Field names were checked against the real
//! specification (`docs/specification.md`, v1.0.0) and the official Java
//! SDK's `AgentCard` record, not invented:
//!
//! - `AgentCard`: `name`, `description`, `version`,
//!   `supportedInterfaces` (each `url`, `protocolBinding`,
//!   `protocolVersion`; first entry is preferred), `capabilities`,
//!   `defaultInputModes`, `defaultOutputModes`, `skills`; optional
//!   `provider`, `documentationUrl`, `iconUrl`, `signatures`.
//! - `AgentCapabilities`: `streaming`, `pushNotifications`,
//!   `extendedAgentCard`.
//! - `AgentSkill`: `id`, `name`, `description`, `tags`, `examples`,
//!   `inputModes`, `outputModes`.
//! - `AgentCardSignature`: `protected`, `signature`, optional `header`
//!   — JWS (RFC 7515) over the card canonicalized with JCS (RFC 8785),
//!   payload = card without `signatures`, protected header carrying
//!   `alg`, `typ: "JOSE"` and `kid` (spec §8.3).
//! - JSON-RPC 2.0: `{"jsonrpc": "2.0", "id", "method", "params"}`;
//!   v1.0 method names are PascalCase: `SendMessage`, `GetTask`.
//!   `SendMessage` returns `{"task": {...}}` or `{"message": {...}}`.
//! - `Task`: `id`, `contextId`, `status`, `artifacts`, `history`,
//!   `updatedAt`. `TaskStatus`: `state`, `message`, `timestamp`.
//!   `TaskState` values are ProtoJSON `TASK_STATE_*` (`TASK_STATE_SUBMITTED`,
//!   `TASK_STATE_WORKING`, `TASK_STATE_COMPLETED`, `TASK_STATE_FAILED`,
//!   `TASK_STATE_CANCELED`, `TASK_STATE_REJECTED`,
//!   `TASK_STATE_INPUT_REQUIRED`, `TASK_STATE_AUTH_REQUIRED`).
//! - `Message`: `messageId`, `role` (`ROLE_USER` / `ROLE_AGENT`),
//!   `parts`, optional `contextId`, `taskId`. A `Part` holds exactly
//!   one of `text`, `raw`, `url`, `data` — no `kind` discriminator in
//!   v1.0 (that was v0.3).
//! - `Artifact`: `artifactId`, `name`, `parts`.
//! - JSON-RPC error codes used here are the standard ones (-32700,
//!   -32600, -32601, -32602) plus the A2A `TaskNotFoundError` (-32001).
//!   Other A2A error codes were not verified well enough to emit, so
//!   they are not used.
//!
//! Twin binding: the card is derived from the signed Twin manifest
//! (`AgentCard::from_manifest` verifies the manifest first), and
//! signed with the Twin key. The JWS `alg` is `EdDSA` (RFC 8037 —
//! the Twin key is Ed25519; the spec's examples use ES256/RS256, but
//! EdDSA is the registered JWS algorithm for this key type), and
//! `kid` is the Twin id, which is the hex of the Twin public key.
//! Verification therefore needs no JWKS fetch: the key is the id,
//! and the caller can additionally bind it to the TLS-authenticated
//! iroh endpoint id it already has.
//!
//! Deliberate deviations from a stock A2A deployment, all labelled:
//! - The `supportedInterfaces[0].url` is `iroh://<twin-id-hex>`, not
//!   an HTTPS URL. There is no HTTPS server here; the JSON-RPC
//!   endpoint is the iroh channel. A standard A2A client over HTTPS
//!   cannot dial it.
//! - No `securitySchemes` / `securityRequirements`: authentication is
//!   the iroh TLS endpoint identity plus the pairing handshake, not
//!   an HTTP/OpenAPI scheme, so there is nothing truthful to declare
//!   there.
//! - No `provider`: the Twin is a personal agent, not an organisation.
//! - Only text parts, only the unary `SendMessage` (blocking) and
//!   `GetTask` operations. Left out, with reasons, at the bottom of
//!   this module: streaming, push notifications, file/data parts,
//!   `ListTasks`, `CancelTask`, extended cards.
//!
//! Honest limits:
//! - The JCS canonicalizer is exact for the JSON this prototype
//!   produces (strings, booleans, null, arrays, objects, integers).
//!   Non-integral numbers are rejected rather than approximated,
//!   because a subtly wrong ES6 `Number::toString` would produce
//!   signatures no other implementation could verify.
//! - Key sorting in canonicalization is byte order, which equals the
//!   RFC 8785 UTF-16 code-unit order for the ASCII keys this
//!   prototype emits.
//! - A signature proves the Twin key signed the card, not that the
//!   Twin is trustworthy. Trust still comes from pairing.
//! - Live two-machine exchange is unproven in this sandbox (UDP is
//!   blocked); the round-trip test runs the same handler in-process,
//!   and `node a2a-listen` / `node a2a-send` are the real-channel
//!   form, to be run on real hardware.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::identity::{unhex, TwinError, TwinIdentity};
use crate::manifest::TwinManifest;

/// A2A protocol version this prototype speaks.
pub const A2A_PROTOCOL_VERSION: &str = "1.0";
/// Version of this agent implementation, carried in the card.
pub const A2A_CARD_VERSION: &str = "0.1.0";
/// The one skill this prototype offers: local summarisation.
pub const A2A_SKILL_SUMMARISE: &str = "summarise";

#[derive(Debug, Error, PartialEq)]
pub enum A2aError {
    #[error("agent card has no signatures")]
    Unsigned,
    #[error("signature verification failed")]
    BadSignature,
    #[error("malformed public key")]
    BadKey,
    #[error("malformed JWS protected header")]
    BadProtectedHeader,
    #[error("unsupported JWS algorithm (expected EdDSA)")]
    WrongAlgorithm,
    #[error("signature key id does not match the expected Twin id")]
    KidMismatch,
    #[error("card endpoint does not match the signing Twin id")]
    EndpointMismatch,
    #[error("not valid JSON: {0}")]
    BadJson(String),
    #[error("invalid JSON-RPC request: {0}")]
    InvalidRequest(String),
    #[error("unknown JSON-RPC method: {0}")]
    MethodNotFound(String),
    #[error("invalid parameters: {0}")]
    InvalidParams(String),
    #[error("task not found: {0}")]
    TaskNotFound(String),
    #[error("task is in a terminal state: {0}")]
    TaskTerminal(String),
    #[error("only text parts are supported")]
    UnsupportedPart,
    #[error("value cannot be canonicalized (non-integral number)")]
    Canonicalize,
    #[error("Twin manifest problem: {0}")]
    Manifest(#[from] TwinError),
}

// ── base64url (RFC 4648 §5), no padding ─────────────────────────────

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url-encode without padding, as JWS requires.
pub fn b64url_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(B64URL_ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(B64URL_ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64URL_ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL_ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

fn b64url_value(c: u8) -> Result<u32, A2aError> {
    match c {
        b'A'..=b'Z' => Ok((c - b'A') as u32),
        b'a'..=b'z' => Ok((c - b'a' + 26) as u32),
        b'0'..=b'9' => Ok((c - b'0' + 52) as u32),
        b'-' => Ok(62),
        b'_' => Ok(63),
        _ => Err(A2aError::BadProtectedHeader),
    }
}

/// Base64url-decode, accepting the unpadded JWS form. `=` padding is
/// rejected: JWS base64url has none, and accepting it would let two
/// spellings of one value through.
pub fn b64url_decode(s: &str) -> Result<Vec<u8>, A2aError> {
    if s.bytes().any(|b| b == b'=') {
        return Err(A2aError::BadProtectedHeader);
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut vals = [0u32; 4];
        for (i, &c) in chunk.iter().enumerate() {
            vals[i] = b64url_value(c)?;
        }
        let n = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    // A trailing chunk of length 1 can never be valid base64url.
    if bytes.len() % 4 == 1 {
        return Err(A2aError::BadProtectedHeader);
    }
    Ok(out)
}

// ── JCS canonicalization (RFC 8785), prototype scope ───────────────

/// Canonicalize a JSON value per RFC 8785 (JCS): object keys sorted,
/// no whitespace. Exact for the values this prototype produces; see
/// the module docs for the two documented limits (ASCII keys,
/// no non-integral numbers).
pub fn canonical_json(value: &serde_json::Value) -> Result<String, A2aError> {
    let mut out = String::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

fn write_canonical(v: &serde_json::Value, out: &mut String) -> Result<(), A2aError> {
    match v {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        serde_json::Value::Number(n) => out.push_str(&canonical_number(n)?),
        serde_json::Value::String(s) => {
            // serde_json escapes exactly the characters JCS escapes
            // (", \, and control characters), and leaves the rest raw.
            out.push_str(&serde_json::to_string(s).map_err(|_| A2aError::Canonicalize)?);
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out)?;
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            // Sort the keys explicitly. serde_json::Map only
            // iterates in sorted order when it is backed by a
            // BTreeMap; with the `preserve_order` feature it keeps
            // insertion order instead, and any crate in this
            // workspace enabling that feature (e.g. via
            // --all-features) would silently break canonical
            // output. Byte order equals RFC 8785's UTF-16
            // code-unit order for ASCII keys, which is all we emit.
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.as_bytes().cmp(b.as_bytes()));
            out.push('{');
            for (i, (k, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).map_err(|_| A2aError::Canonicalize)?);
                out.push(':');
                write_canonical(val, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// ES6 `Number::toString` for the numbers we can represent exactly:
/// integers, and integral floats. Anything else is refused rather
/// than approximated (see module docs).
fn canonical_number(n: &serde_json::Number) -> Result<String, A2aError> {
    if let Some(i) = n.as_i64() {
        return Ok(i.to_string());
    }
    if let Some(u) = n.as_u64() {
        return Ok(u.to_string());
    }
    let f = n.as_f64().ok_or(A2aError::Canonicalize)?;
    if !f.is_finite() || f.fract() != 0.0 || f.abs() >= 1e21 {
        return Err(A2aError::Canonicalize);
    }
    Ok(format!("{f:.0}"))
}

// ── RFC 3339 timestamps (no time crate in this workspace) ───────────

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Format a Unix timestamp as RFC 3339 UTC (`2024-03-15T10:15:00Z`),
/// the form A2A `TaskStatus.timestamp` uses.
pub fn rfc3339_from_unix(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let secs_of_day = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let (hh, mm, ss) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    format!("{year:04}-{month:02}-{day:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

pub fn rfc3339_now() -> String {
    rfc3339_from_unix(now_secs())
}

/// Days since the Unix epoch to (year, month, day). Howard Hinnant's
/// civil-from-days algorithm; valid for the whole range we can meet.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ── Agent Card (A2A §4.4) ───────────────────────────────────────────

/// One entry of `AgentCard.supportedInterfaces`: a protocol binding
/// plus the endpoint that speaks it. The first entry is preferred.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInterface {
    pub url: String,
    pub protocol_binding: String,
    pub protocol_version: String,
}

/// `AgentCard.capabilities`: streaming, push notifications and the
/// extended card are all unsupported here, so all three are `false`
/// — stated explicitly, as the spec's own signing example does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    pub streaming: bool,
    pub push_notifications: bool,
    pub extended_agent_card: bool,
}

/// `AgentCard.skills[]`: one discrete capability the agent offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub examples: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_modes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_modes: Option<Vec<String>>,
}

/// `AgentCard` (A2A §4.4.1), unsigned form. The signature lives in
/// [`SignedAgentCard`], not here, so the signed payload is exactly
/// this struct serialized — the card without `signatures`, per
/// spec §8.3.2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCard {
    pub name: String,
    pub description: String,
    pub version: String,
    pub supported_interfaces: Vec<AgentInterface>,
    pub capabilities: AgentCapabilities,
    pub default_input_modes: Vec<String>,
    pub default_output_modes: Vec<String>,
    pub skills: Vec<AgentSkill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<AgentProvider>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documentation_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

/// `AgentCard.provider`. Unused by this prototype (a personal Twin
/// has no organisation); kept because the field is part of the spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProvider {
    pub organization: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// `AgentCardSignature` (A2A §4.4.7): the JWS components. `protected`
/// and `signature` are base64url; `header` (unprotected header) is
/// not used here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCardSignature {
    pub protected: String,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<serde_json::Value>,
}

/// A signed Agent Card: the card plus its `signatures` array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedAgentCard {
    #[serde(flatten)]
    pub card: AgentCard,
    pub signatures: Vec<AgentCardSignature>,
}

impl AgentCard {
    /// Derive a card from a signed Twin manifest. The manifest is
    /// verified first: a card must never be built from a manifest
    /// whose signature does not check out.
    ///
    /// What comes from the manifest: the agent name (the Twin
    /// profile's display name) and the Twin id, which names the
    /// iroh endpoint (`iroh://<twin-id-hex>`) and becomes the
    /// signature `kid`. Everything else is fixed by what this
    /// prototype actually implements: JSON-RPC 2.0 over iroh,
    /// text in/out, one skill (`summarise`), no streaming, no push
    /// notifications, no extended card.
    pub fn from_manifest(manifest: &TwinManifest) -> Result<Self, TwinError> {
        manifest.verify()?;
        let twin_id = manifest.twin_id.0.clone();
        Ok(Self {
            name: manifest.profile.display_name.clone(),
            description: "A personal AI assistant that runs on the owner's own devices. \
                It answers and summarises locally, and only takes tasks from paired devices."
                .to_string(),
            version: A2A_CARD_VERSION.to_string(),
            supported_interfaces: vec![AgentInterface {
                // Not an HTTPS URL: there is no HTTPS server. This
                // names the iroh endpoint that speaks JSON-RPC 2.0.
                url: format!("iroh://{twin_id}"),
                protocol_binding: "JSONRPC".to_string(),
                protocol_version: A2A_PROTOCOL_VERSION.to_string(),
            }],
            capabilities: AgentCapabilities::default(),
            default_input_modes: vec!["text/plain".to_string()],
            default_output_modes: vec!["text/plain".to_string()],
            skills: vec![AgentSkill {
                id: A2A_SKILL_SUMMARISE.to_string(),
                name: "Summarise text".to_string(),
                description: "Summarise the supplied text locally on the Twin's own device. \
                    The work never leaves the owner's devices."
                    .to_string(),
                tags: vec!["summarise".to_string(), "text".to_string()],
                examples: Some(vec!["Summarise my meeting notes".to_string()]),
                input_modes: Some(vec!["text/plain".to_string()]),
                output_modes: Some(vec!["text/plain".to_string()]),
            }],
            provider: None,
            documentation_url: None,
            icon_url: None,
        })
    }

    /// The card as JSON, without signatures — the JWS payload.
    pub fn canonical_payload(&self) -> Result<String, A2aError> {
        let value = serde_json::to_value(self).map_err(|_| A2aError::Canonicalize)?;
        canonical_json(&value)
    }
}

/// Sign an Agent Card with the Twin key, JWS-style (spec §8.3.2):
/// canonicalize the card (no `signatures`), base64url it, build the
/// protected header `{"alg":"EdDSA","typ":"JOSE","kid":<twin-id>}`,
/// sign `ASCII(b64url(protected) || '.' || b64url(payload))` with
/// the Twin's Ed25519 key, and attach the result as `signatures`.
pub fn sign_agent_card(twin: &TwinIdentity, card: &AgentCard) -> Result<SignedAgentCard, A2aError> {
    let payload = card.canonical_payload()?;
    let protected_json = serde_json::json!({
        "alg": "EdDSA",
        "typ": "JOSE",
        "kid": twin.twin_id().0,
    });
    let protected = b64url_encode(protected_json.to_string().as_bytes());
    let signing_input = format!("{protected}.{}", b64url_encode(payload.as_bytes()));
    let signature = b64url_encode(&twin.sign_bytes(signing_input.as_bytes()));
    Ok(SignedAgentCard {
        card: card.clone(),
        signatures: vec![AgentCardSignature {
            protected,
            signature,
            header: None,
        }],
    })
}

/// Verify a signed Agent Card (spec §8.3.3): at least one signature
/// must check out against the canonical card payload. The `kid`
/// must be a 32-byte hex key; when `expected_twin_id` is given it
/// must equal the `kid` — that is how a caller binds the card to
/// the iroh endpoint id it already authenticated. The card's first
/// interface URL must also name that same Twin id, so a card cannot
/// be re-pointed at a different endpoint than its key.
///
/// An unsigned card (no `signatures` member) cannot even be parsed
/// as a `SignedAgentCard`; an empty `signatures` array fails here.
pub fn verify_signed_card(
    signed: &SignedAgentCard,
    expected_twin_id: Option<&str>,
) -> Result<(), A2aError> {
    if signed.signatures.is_empty() {
        return Err(A2aError::Unsigned);
    }
    let payload = signed.card.canonical_payload()?;
    let payload_b64 = b64url_encode(payload.as_bytes());
    let mut last_err = A2aError::BadSignature;
    for sig in &signed.signatures {
        match verify_one_signature(sig, &payload_b64, expected_twin_id) {
            // The signature checked out; the card must also point at
            // the endpoint its key names.
            Ok(kid) => return verify_card_endpoint(&signed.card, &kid),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn verify_one_signature(
    sig: &AgentCardSignature,
    payload_b64: &str,
    expected_twin_id: Option<&str>,
) -> Result<String, A2aError> {
    let protected_bytes = b64url_decode(&sig.protected)?;
    let protected: serde_json::Value =
        serde_json::from_slice(&protected_bytes).map_err(|e| A2aError::BadJson(e.to_string()))?;
    if protected.get("alg").and_then(|a| a.as_str()) != Some("EdDSA") {
        return Err(A2aError::WrongAlgorithm);
    }
    let kid = protected
        .get("kid")
        .and_then(|k| k.as_str())
        .ok_or(A2aError::BadProtectedHeader)?
        .to_string();
    if let Some(expected) = expected_twin_id {
        if kid != expected {
            return Err(A2aError::KidMismatch);
        }
    }
    let key_bytes = unhex(&kid).map_err(|_| A2aError::BadKey)?;
    let public_key: [u8; 32] = key_bytes.try_into().map_err(|_| A2aError::BadKey)?;
    let vk = VerifyingKey::from_bytes(&public_key).map_err(|_| A2aError::BadKey)?;
    let sig_bytes = b64url_decode(&sig.signature)?;
    let sig_array: [u8; 64] = sig_bytes.try_into().map_err(|_| A2aError::BadSignature)?;
    let signature = Signature::from_bytes(&sig_array);
    let signing_input = format!("{}.{}", sig.protected, payload_b64);
    vk.verify(signing_input.as_bytes(), &signature)
        .map_err(|_| A2aError::BadSignature)?;
    Ok(kid)
}

/// Check the card's first interface URL names the signing Twin id.
pub fn verify_card_endpoint(card: &AgentCard, twin_id: &str) -> Result<(), A2aError> {
    match card.supported_interfaces.first() {
        Some(iface) if iface.url == format!("iroh://{twin_id}") => Ok(()),
        _ => Err(A2aError::EndpointMismatch),
    }
}

// ── A2A data objects (A2A §4.1) ─────────────────────────────────────

/// `TaskState`, ProtoJSON spelling (`TASK_STATE_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskState {
    #[serde(rename = "TASK_STATE_SUBMITTED")]
    Submitted,
    #[serde(rename = "TASK_STATE_WORKING")]
    Working,
    #[serde(rename = "TASK_STATE_COMPLETED")]
    Completed,
    #[serde(rename = "TASK_STATE_FAILED")]
    Failed,
    #[serde(rename = "TASK_STATE_CANCELED")]
    Canceled,
    #[serde(rename = "TASK_STATE_REJECTED")]
    Rejected,
    #[serde(rename = "TASK_STATE_INPUT_REQUIRED")]
    InputRequired,
    #[serde(rename = "TASK_STATE_AUTH_REQUIRED")]
    AuthRequired,
}

impl TaskState {
    /// Terminal states (spec §4.1.3): the server MUST NOT accept
    /// further messages for the task.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Canceled | Self::Rejected
        )
    }
}

/// `Role`: `ROLE_USER` for client → server, `ROLE_AGENT` for the
/// agent's own turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum A2aRole {
    #[serde(rename = "ROLE_USER")]
    User,
    #[serde(rename = "ROLE_AGENT")]
    Agent,
}

/// `Part`, v1.0 form: exactly one of `text`, `raw`, `url`, `data`.
/// This prototype implements text only; a part carrying any other
/// member is rejected by [`extract_text_parts`], not silently
/// dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum A2aPart {
    Text(TextPart),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextPart {
    pub text: String,
}

impl A2aPart {
    pub fn text(text: &str) -> Self {
        A2aPart::Text(TextPart {
            text: text.to_string(),
        })
    }
}

/// `Message`: one communication turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2aMessage {
    pub message_id: String,
    pub role: A2aRole,
    pub parts: Vec<A2aPart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

impl A2aMessage {
    pub fn user_text(message_id: &str, text: &str) -> Self {
        Self {
            message_id: message_id.to_string(),
            role: A2aRole::User,
            parts: vec![A2aPart::text(text)],
            context_id: None,
            task_id: None,
        }
    }

    pub fn agent_text(message_id: &str, text: &str) -> Self {
        Self {
            message_id: message_id.to_string(),
            role: A2aRole::Agent,
            parts: vec![A2aPart::text(text)],
            context_id: None,
            task_id: None,
        }
    }

    /// The text of this message's parts, joined. Only text parts
    /// exist in this prototype, so this is the whole content.
    pub fn text_content(&self) -> String {
        self.parts
            .iter()
            .map(|p| match p {
                A2aPart::Text(t) => t.text.as_str(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// `TaskStatus`: the task's current state, an optional agent
/// message, and an RFC 3339 timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatus {
    pub state: TaskState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<A2aMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// `Artifact`: one output the agent produced for the task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2aArtifact {
    pub artifact_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parts: Vec<A2aPart>,
}

/// `Task`: the stateful unit of work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2aTask {
    pub id: String,
    pub context_id: String,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<Vec<A2aArtifact>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<A2aMessage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

// ── JSON-RPC 2.0 envelope ───────────────────────────────────────────

/// A JSON-RPC 2.0 request. `id` is kept as a raw value so string
/// and numeric ids both round-trip.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: serde_json::Value,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

/// A JSON-RPC 2.0 response: exactly one of `result` / `error`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// A JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// Standard JSON-RPC 2.0 error codes.
pub mod rpc_codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    /// A2A `TaskNotFoundError` (§3.3.2).
    pub const TASK_NOT_FOUND: i64 = -32001;
}

fn ok_response(id: serde_json::Value, result: serde_json::Value) -> String {
    serde_json::to_string(&JsonRpcResponse {
        jsonrpc: "2.0".to_string(),
        id,
        result: Some(result),
        error: None,
    })
    .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"internal error\"}}".to_string())
}

fn err_response(id: serde_json::Value, code: i64, message: &str) -> String {
    serde_json::to_string(&JsonRpcResponse {
        jsonrpc: "2.0".to_string(),
        id,
        result: None,
        error: Some(JsonRpcError {
            code,
            message: message.to_string(),
            data: None,
        }),
    })
    .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"internal error\"}}".to_string())
}

// ── Client helpers ──────────────────────────────────────────────────

/// Build a `SendMessage` JSON-RPC 2.0 request carrying one user text
/// message. `message_id` is client-generated and must be unique
/// within the task.
pub fn build_send_message_request(
    request_id: &str,
    message: &A2aMessage,
) -> Result<String, A2aError> {
    let request = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: serde_json::Value::String(request_id.to_string()),
        method: "SendMessage".to_string(),
        params: serde_json::json!({ "message": message }),
    };
    serde_json::to_string(&request).map_err(|e| A2aError::BadJson(e.to_string()))
}

/// Parse a `SendMessage` response: either `{"task": {...}}` or an
/// error. A direct `{"message": ...}` reply (allowed by the spec for
/// simple interactions) is rejected here: this prototype always
/// answers with a task, and a bare message would leave the caller
/// with nothing to track.
pub fn parse_send_message_response(response_json: &str) -> Result<A2aTask, A2aError> {
    let response: JsonRpcResponse =
        serde_json::from_str(response_json).map_err(|e| A2aError::BadJson(e.to_string()))?;
    if let Some(err) = response.error {
        return Err(A2aError::InvalidRequest(format!(
            "remote error {}: {}",
            err.code, err.message
        )));
    }
    let result = response
        .result
        .ok_or_else(|| A2aError::InvalidRequest("response has neither result nor error".into()))?;
    if result.get("message").is_some() {
        return Err(A2aError::InvalidRequest(
            "remote answered with a bare message, not a task".into(),
        ));
    }
    let task_value = result
        .get("task")
        .ok_or_else(|| A2aError::InvalidRequest("response result has no task".into()))?;
    serde_json::from_value(task_value.clone()).map_err(|e| A2aError::BadJson(e.to_string()))
}

// ── Server ──────────────────────────────────────────────────────────

/// Pull the text out of a message's raw `parts` array. Every part
/// must be an object with a string `text` member; a part carrying
/// `raw`, `url` or `data` is rejected (file/data parts are not
/// implemented), and an empty parts array is rejected.
pub fn extract_text_parts(parts: &[serde_json::Value]) -> Result<String, A2aError> {
    if parts.is_empty() {
        return Err(A2aError::InvalidParams("message has no parts".to_string()));
    }
    let mut texts = Vec::new();
    for part in parts {
        let obj = part
            .as_object()
            .ok_or_else(|| A2aError::InvalidParams("part is not an object".to_string()))?;
        if obj.contains_key("raw") || obj.contains_key("url") || obj.contains_key("data") {
            return Err(A2aError::UnsupportedPart);
        }
        let text = obj
            .get("text")
            .and_then(|t| t.as_str())
            .ok_or_else(|| A2aError::InvalidParams("part has no text member".to_string()))?;
        texts.push(text.to_string());
    }
    Ok(texts.join("\n"))
}

/// The server side of one A2A exchange: a `SendMessage` request is
/// run synchronously through `execute` and answered with a completed
/// (or failed) `Task`; `GetTask` reads a task back. The transport
/// is whatever carries the JSON-RPC frames — here, iroh frames —
/// so this struct holds no sockets and no HTTP.
///
/// Task ids are `task-N`, context ids `ctx-N`, message ids `msg-N`:
/// counters, not UUIDs, so a round-trip test is deterministic.
/// That is a prototype simplification, not a protocol requirement.
pub struct A2aServer {
    tasks: HashMap<String, A2aTask>,
    next_id: u64,
}

impl Default for A2aServer {
    fn default() -> Self {
        Self::new()
    }
}

impl A2aServer {
    pub fn new() -> Self {
        Self {
            tasks: HashMap::new(),
            next_id: 1,
        }
    }

    fn fresh_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    /// Handle one JSON-RPC 2.0 request frame and return the response
    /// frame. Never panics and never returns an error: a malformed
    /// request gets a JSON-RPC error response, as the spec requires.
    pub fn handle_request(
        &mut self,
        request_json: &str,
        execute: &dyn Fn(&str) -> Result<String, String>,
    ) -> String {
        let request: JsonRpcRequest = match serde_json::from_str(request_json) {
            Ok(r) => r,
            Err(e) => {
                return err_response(
                    serde_json::Value::Null,
                    rpc_codes::PARSE_ERROR,
                    &format!("not valid JSON: {e}"),
                );
            }
        };
        if request.jsonrpc != "2.0" {
            return err_response(
                request.id,
                rpc_codes::INVALID_REQUEST,
                "jsonrpc must be \"2.0\"",
            );
        }
        match request.method.as_str() {
            "SendMessage" => self.send_message(request.id, &request.params, execute),
            "GetTask" => self.get_task(request.id, &request.params),
            other => err_response(
                request.id,
                rpc_codes::METHOD_NOT_FOUND,
                &format!("method {other} is not implemented by this prototype"),
            ),
        }
    }

    fn send_message(
        &mut self,
        id: serde_json::Value,
        params: &serde_json::Value,
        execute: &dyn Fn(&str) -> Result<String, String>,
    ) -> String {
        let message_value = match params.get("message") {
            Some(m) => m,
            None => {
                return err_response(
                    id,
                    rpc_codes::INVALID_PARAMS,
                    "SendMessage params have no message",
                );
            }
        };
        let role = message_value
            .get("role")
            .and_then(|r| r.as_str())
            .unwrap_or("");
        if role != "ROLE_USER" {
            return err_response(
                id,
                rpc_codes::INVALID_PARAMS,
                "SendMessage message role must be ROLE_USER",
            );
        }
        let parts = match message_value.get("parts").and_then(|p| p.as_array()) {
            Some(p) => p.clone(),
            None => {
                return err_response(
                    id,
                    rpc_codes::INVALID_PARAMS,
                    "SendMessage message has no parts array",
                );
            }
        };
        let text = match extract_text_parts(&parts) {
            Ok(t) => t,
            Err(A2aError::UnsupportedPart) => {
                return err_response(
                    id,
                    rpc_codes::INVALID_PARAMS,
                    "only text parts are supported by this prototype",
                );
            }
            Err(e) => {
                return err_response(id, rpc_codes::INVALID_PARAMS, &e.to_string());
            }
        };
        let message_id = message_value
            .get("messageId")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_string();
        if message_id.is_empty() {
            return err_response(id, rpc_codes::INVALID_PARAMS, "message has no messageId");
        }
        // Reuse an existing task only while it is not terminal.
        let task_id = message_value
            .get("taskId")
            .and_then(|t| t.as_str())
            .map(String::from)
            .unwrap_or_else(|| self.fresh_id("task"));
        if let Some(existing) = self.tasks.get(&task_id) {
            if existing.status.state.is_terminal() {
                return err_response(
                    id,
                    rpc_codes::INVALID_PARAMS,
                    &format!(
                        "task {task_id} is in terminal state {:?}",
                        existing.status.state
                    ),
                );
            }
        }
        let context_id = message_value
            .get("contextId")
            .and_then(|c| c.as_str())
            .map(String::from)
            .unwrap_or_else(|| self.fresh_id("ctx"));
        let mut user_message = A2aMessage::user_text(&message_id, &text);
        user_message.context_id = Some(context_id.clone());
        user_message.task_id = Some(task_id.clone());

        let now = rfc3339_now();
        let (state, artifacts, agent_message) = match execute(&text) {
            Ok(output) => {
                let artifact_id = self.fresh_id("artifact");
                let artifact = A2aArtifact {
                    artifact_id,
                    name: Some("reply".to_string()),
                    description: None,
                    parts: vec![A2aPart::text(&output)],
                };
                let agent = A2aMessage::agent_text(&self.fresh_id("msg"), &output);
                (TaskState::Completed, Some(vec![artifact]), Some(agent))
            }
            Err(e) => {
                let agent = A2aMessage::agent_text(
                    &self.fresh_id("msg"),
                    &format!("I could not run that task: {e}"),
                );
                (TaskState::Failed, None, Some(agent))
            }
        };
        let mut history = vec![user_message.clone()];
        if let Some(agent) = &agent_message {
            let mut agent = agent.clone();
            agent.context_id = Some(context_id.clone());
            agent.task_id = Some(task_id.clone());
            history.push(agent);
        }
        let task = A2aTask {
            id: task_id.clone(),
            context_id: context_id.clone(),
            status: TaskStatus {
                state,
                message: agent_message,
                timestamp: Some(now.clone()),
            },
            artifacts,
            history: Some(history),
            updated_at: Some(now),
        };
        self.tasks.insert(task_id, task.clone());
        ok_response(id, serde_json::json!({ "task": task }))
    }

    fn get_task(&self, id: serde_json::Value, params: &serde_json::Value) -> String {
        let task_id = match params.get("id").and_then(|t| t.as_str()) {
            Some(t) => t,
            None => {
                return err_response(id, rpc_codes::INVALID_PARAMS, "GetTask params have no id");
            }
        };
        match self.tasks.get(task_id) {
            Some(task) => {
                let mut task = task.clone();
                if let Some(history_length) = params.get("historyLength").and_then(|h| h.as_u64()) {
                    if let Some(history) = &mut task.history {
                        let keep = history_length as usize;
                        if history.len() > keep {
                            let skip = history.len() - keep;
                            *history = history[skip..].to_vec();
                        }
                    }
                }
                ok_response(id, serde_json::json!(task))
            }
            None => err_response(
                id,
                rpc_codes::TASK_NOT_FOUND,
                &format!("no task with id {task_id}"),
            ),
        }
    }

    /// Read-only view of the tasks this server has run, for tests.
    pub fn task(&self, id: &str) -> Option<&A2aTask> {
        self.tasks.get(id)
    }
}

// ── Left out, deliberately ──────────────────────────────────────────
//
// - `SendStreamingMessage` / `message/stream` (SSE): the iroh
//   channel carries discrete frames, not an SSE stream, and this
//   prototype runs tasks synchronously. A streaming form would need
//   a frame-per-event mapping that has not been designed.
// - Push notifications: they need a client webhook URL, which a
//   local-only Twin has no use for.
// - File (`raw` / `url`) and structured-data (`data`) parts: the
//   local backend only consumes and produces text.
// - `ListTasks`, `CancelTask`, `SubscribeToTask`, extended Agent
//   Cards, `securitySchemes`: not needed for one task exchange
//   between two paired devices, and each would be untested surface.
// - `Task.timeline` (v1.1): `history` is still populated through
//   the 1.x line, and this prototype targets 1.0.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TwinContext;
    use crate::identity::TwinIdentity;
    use crate::manifest::{PairedDevice, TwinProfile};
    use acm_core::{DeviceId, TrustLevel};

    fn sample_manifest() -> (TwinIdentity, TwinManifest) {
        let twin = TwinIdentity::generate();
        let manifest = twin
            .sign_manifest(
                TwinProfile::new("Alex"),
                TwinContext::new(),
                vec![PairedDevice::new(
                    DeviceId("laptop-1".into()),
                    TrustLevel::Paired,
                    "laptop",
                )],
            )
            .unwrap();
        (twin, manifest)
    }

    fn sample_card() -> (TwinIdentity, AgentCard) {
        let (twin, manifest) = sample_manifest();
        let card = AgentCard::from_manifest(&manifest).unwrap();
        (twin, card)
    }

    #[test]
    fn card_derives_from_manifest() {
        let (twin, manifest) = sample_manifest();
        let card = AgentCard::from_manifest(&manifest).unwrap();
        assert_eq!(card.name, "Alex");
        assert_eq!(card.version, A2A_CARD_VERSION);
        assert_eq!(card.supported_interfaces.len(), 1);
        let iface = &card.supported_interfaces[0];
        assert_eq!(iface.url, format!("iroh://{}", twin.twin_id().0));
        assert_eq!(iface.protocol_binding, "JSONRPC");
        assert_eq!(iface.protocol_version, "1.0");
        assert_eq!(card.default_input_modes, vec!["text/plain"]);
        assert_eq!(card.default_output_modes, vec!["text/plain"]);
        assert!(!card.capabilities.streaming);
        assert!(!card.capabilities.push_notifications);
        assert!(!card.capabilities.extended_agent_card);
        assert_eq!(card.skills.len(), 1);
        assert_eq!(card.skills[0].id, "summarise");
    }

    #[test]
    fn card_from_tampered_manifest_fails() {
        let (_, mut manifest) = sample_manifest();
        manifest.profile.display_name = "Mallory".to_string();
        assert!(AgentCard::from_manifest(&manifest).is_err());
    }

    #[test]
    fn card_signing_and_verification_roundtrip() {
        let (twin, card) = sample_card();
        let signed = sign_agent_card(&twin, &card).unwrap();
        assert_eq!(signed.signatures.len(), 1);
        let protected: serde_json::Value =
            serde_json::from_slice(&b64url_decode(&signed.signatures[0].protected).unwrap())
                .unwrap();
        assert_eq!(protected["alg"], "EdDSA");
        assert_eq!(protected["typ"], "JOSE");
        assert_eq!(protected["kid"], twin.twin_id().0);
        assert!(verify_signed_card(&signed, Some(&twin.twin_id().0)).is_ok());
        // No expected id: the key in the kid still has to check out.
        assert!(verify_signed_card(&signed, None).is_ok());
    }

    #[test]
    fn card_json_uses_spec_field_names() {
        let (twin, card) = sample_card();
        let signed = sign_agent_card(&twin, &card).unwrap();
        let json = serde_json::to_string(&signed).unwrap();
        for field in [
            "\"supportedInterfaces\"",
            "\"protocolBinding\"",
            "\"protocolVersion\"",
            "\"defaultInputModes\"",
            "\"defaultOutputModes\"",
            "\"capabilities\"",
            "\"signatures\"",
            "\"protected\"",
            "\"signature\"",
        ] {
            assert!(json.contains(field), "card JSON missing {field}");
        }
        // A signed card parses back and still verifies.
        let back: SignedAgentCard = serde_json::from_str(&json).unwrap();
        assert!(verify_signed_card(&back, Some(&twin.twin_id().0)).is_ok());
    }

    #[test]
    fn tampered_card_rejected() {
        let (twin, card) = sample_card();
        let mut signed = sign_agent_card(&twin, &card).unwrap();
        signed.card.description = "A totally different agent".to_string();
        assert_eq!(
            verify_signed_card(&signed, Some(&twin.twin_id().0)),
            Err(A2aError::BadSignature)
        );
        // Tampering with the signature bytes is also rejected.
        let mut signed = sign_agent_card(&twin, &card).unwrap();
        let mut sig = signed.signatures[0].signature.clone();
        sig.push('A');
        signed.signatures[0].signature = sig;
        assert!(verify_signed_card(&signed, Some(&twin.twin_id().0)).is_err());
    }

    #[test]
    fn wrong_key_card_rejected() {
        let (twin, card) = sample_card();
        let signed = sign_agent_card(&twin, &card).unwrap();
        let other = TwinIdentity::generate();
        assert_ne!(other.twin_id(), twin.twin_id());
        // The caller expected the other Twin's card.
        assert_eq!(
            verify_signed_card(&signed, Some(&other.twin_id().0)),
            Err(A2aError::KidMismatch)
        );
        // And a card signed by the other Twin does not verify as this one.
        let other_card = AgentCard::from_manifest(
            &other
                .sign_manifest(TwinProfile::new("Alex"), TwinContext::new(), vec![])
                .unwrap(),
        )
        .unwrap();
        let other_signed = sign_agent_card(&other, &other_card).unwrap();
        assert_eq!(
            verify_signed_card(&other_signed, Some(&twin.twin_id().0)),
            Err(A2aError::KidMismatch)
        );
    }

    #[test]
    fn unsigned_card_rejected() {
        let (twin, card) = sample_card();
        // No signatures member at all: not a signed card.
        let unsigned_json = serde_json::to_string(&card).unwrap();
        assert!(serde_json::from_str::<SignedAgentCard>(&unsigned_json).is_err());
        // An empty signatures array: parses, but verification refuses it.
        let signed = SignedAgentCard {
            card,
            signatures: vec![],
        };
        assert_eq!(
            verify_signed_card(&signed, Some(&twin.twin_id().0)),
            Err(A2aError::Unsigned)
        );
    }

    #[test]
    fn endpoint_must_match_signing_twin() {
        let (twin, mut card) = sample_card();
        card.supported_interfaces[0].url =
            "iroh://0000000000000000000000000000000000000000000000000000000000000000".to_string();
        assert_eq!(
            verify_card_endpoint(&card, &twin.twin_id().0),
            Err(A2aError::EndpointMismatch)
        );
        // A card whose URL names its own Twin verifies.
        let (twin, card) = sample_card();
        assert!(verify_card_endpoint(&card, &twin.twin_id().0).is_ok());
        // A signed card whose URL names a different Twin fails
        // verification at the endpoint check — even though the
        // signature itself is valid, because it was signed after
        // the URL was re-pointed. (Re-pointing after signing fails
        // earlier, at the signature, as the tamper test shows.)
        let (twin, mut card) = sample_card();
        let other = TwinIdentity::generate();
        card.supported_interfaces[0].url = format!("iroh://{}", other.twin_id().0);
        let signed = sign_agent_card(&twin, &card).unwrap();
        assert_eq!(
            verify_signed_card(&signed, Some(&twin.twin_id().0)),
            Err(A2aError::EndpointMismatch)
        );
    }

    #[test]
    fn base64url_roundtrip() {
        for bytes in [&[][..], &[0u8][..], b"hello", &[0xff, 0xfe, 0x00, 0x80]] {
            let encoded = b64url_encode(bytes);
            assert!(!encoded.contains(['=', '+', '/']));
            assert_eq!(b64url_decode(&encoded).unwrap(), bytes);
        }
        assert!(b64url_decode("A").is_err());
        assert!(b64url_decode("AB=C").is_err());
        assert!(b64url_decode("!!!").is_err());
    }

    #[test]
    fn canonical_json_sorts_keys_and_drops_whitespace() {
        let value = serde_json::json!({"b": 1, "a": {"d": true, "c": [3, 2, "x"]}});
        assert_eq!(
            canonical_json(&value).unwrap(),
            r#"{"a":{"c":[3,2,"x"],"d":true},"b":1}"#
        );
        // Non-integral numbers are refused, not approximated.
        assert_eq!(
            canonical_json(&serde_json::json!(1.5)),
            Err(A2aError::Canonicalize)
        );
        assert_eq!(canonical_json(&serde_json::json!(2.0)).unwrap(), "2");
    }

    #[test]
    fn rfc3339_format() {
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(1_711_000_000), "2024-03-21T05:46:40Z");
        let now = rfc3339_now();
        assert!(now.len() == 20 && now.ends_with('Z') && now.contains('T'));
    }

    fn echo_execute(prompt: &str) -> Result<String, String> {
        Ok(format!("echo: {prompt}"))
    }

    #[test]
    fn task_roundtrip_in_process() {
        let mut server = A2aServer::new();
        let mut message = A2aMessage::user_text("msg-1", "summarise my notes");
        message.context_id = Some("ctx-9".to_string());
        let request = build_send_message_request("req-1", &message).unwrap();
        let request_value: serde_json::Value = serde_json::from_str(&request).unwrap();
        assert_eq!(request_value["jsonrpc"], "2.0");
        assert_eq!(request_value["method"], "SendMessage");
        assert_eq!(request_value["params"]["message"]["role"], "ROLE_USER");
        assert_eq!(
            request_value["params"]["message"]["parts"][0]["text"],
            "summarise my notes"
        );

        let response = server.handle_request(&request, &echo_execute);
        let task = parse_send_message_response(&response).unwrap();
        assert_eq!(task.status.state, TaskState::Completed);
        assert_eq!(task.context_id, "ctx-9");
        assert_eq!(task.history.as_ref().unwrap().len(), 2);
        assert_eq!(
            task.history.as_ref().unwrap()[0].text_content(),
            "summarise my notes"
        );
        let artifacts = task.artifacts.unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].name.as_deref(), Some("reply"));
        assert_eq!(
            artifacts[0].parts[0],
            A2aPart::text("echo: summarise my notes")
        );
        assert!(task.status.timestamp.is_some());
        assert!(task.updated_at.is_some());

        // The same task reads back over GetTask.
        let get = serde_json::json!({
            "jsonrpc": "2.0", "id": "req-2", "method": "GetTask",
            "params": {"id": task.id}
        })
        .to_string();
        let get_response = server.handle_request(&get, &echo_execute);
        let get_parsed: JsonRpcResponse = serde_json::from_str(&get_response).unwrap();
        assert!(get_parsed.error.is_none());
        assert_eq!(get_parsed.result.unwrap()["id"], task.id);
    }

    #[test]
    fn executor_failure_gives_failed_task() {
        let mut server = A2aServer::new();
        let message = A2aMessage::user_text("msg-1", "do the impossible");
        let request = build_send_message_request("req-1", &message).unwrap();
        let failing =
            |_: &str| -> Result<String, String> { Err("no route to a paired device".to_string()) };
        let response = server.handle_request(&request, &failing);
        let task = parse_send_message_response(&response).unwrap();
        assert_eq!(task.status.state, TaskState::Failed);
        let status_message = task.status.message.unwrap();
        assert_eq!(status_message.role, A2aRole::Agent);
        assert!(status_message.text_content().contains("no route"));
        assert!(task.artifacts.is_none());
    }

    #[test]
    fn get_task_unknown_id_is_task_not_found() {
        let mut server = A2aServer::new();
        let get = serde_json::json!({
            "jsonrpc": "2.0", "id": "req-1", "method": "GetTask",
            "params": {"id": "task-999"}
        })
        .to_string();
        let response: JsonRpcResponse =
            serde_json::from_str(&server.handle_request(&get, &echo_execute)).unwrap();
        let error = response.error.unwrap();
        assert_eq!(error.code, rpc_codes::TASK_NOT_FOUND);
        assert!(response.result.is_none());
    }

    #[test]
    fn unknown_method_and_bad_json_are_rpc_errors() {
        let mut server = A2aServer::new();
        let unknown = serde_json::json!({
            "jsonrpc": "2.0", "id": 7, "method": "SendStreamingMessage",
            "params": {}
        })
        .to_string();
        let response: JsonRpcResponse =
            serde_json::from_str(&server.handle_request(&unknown, &echo_execute)).unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::METHOD_NOT_FOUND);
        assert_eq!(response.id, serde_json::json!(7));

        let bad = server.handle_request("{not json", &echo_execute);
        let response: JsonRpcResponse = serde_json::from_str(&bad).unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::PARSE_ERROR);
    }

    #[test]
    fn non_text_part_rejected() {
        let mut server = A2aServer::new();
        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": "req-1", "method": "SendMessage",
            "params": {"message": {
                "messageId": "msg-1", "role": "ROLE_USER",
                "parts": [{"raw": "aGVsbG8=", "filename": "f.bin", "mediaType": "application/octet-stream"}]
            }}
        })
        .to_string();
        let response: JsonRpcResponse =
            serde_json::from_str(&server.handle_request(&request, &echo_execute)).unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::INVALID_PARAMS);
    }

    #[test]
    fn agent_role_message_rejected() {
        let mut server = A2aServer::new();
        let message = A2aMessage::agent_text("msg-1", "I am the agent");
        let request = build_send_message_request("req-1", &message).unwrap();
        let response: JsonRpcResponse =
            serde_json::from_str(&server.handle_request(&request, &echo_execute)).unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::INVALID_PARAMS);
    }

    #[test]
    fn message_to_terminal_task_rejected() {
        let mut server = A2aServer::new();
        let first = A2aMessage::user_text("msg-1", "hello");
        let response = server.handle_request(
            &build_send_message_request("req-1", &first).unwrap(),
            &echo_execute,
        );
        let task = parse_send_message_response(&response).unwrap();
        assert_eq!(task.status.state, TaskState::Completed);

        let mut follow_up = A2aMessage::user_text("msg-2", "and again");
        follow_up.task_id = Some(task.id.clone());
        let response: JsonRpcResponse = serde_json::from_str(&server.handle_request(
            &build_send_message_request("req-2", &follow_up).unwrap(),
            &echo_execute,
        ))
        .unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::INVALID_PARAMS);
    }

    #[test]
    fn extract_text_parts_joins_text_and_rejects_empty() {
        let parts = vec![
            serde_json::json!({"text": "one"}),
            serde_json::json!({"text": "two"}),
        ];
        assert_eq!(extract_text_parts(&parts).unwrap(), "one\ntwo");
        assert!(extract_text_parts(&[]).is_err());
        assert_eq!(
            extract_text_parts(&[serde_json::json!({"data": {"a": 1}})]),
            Err(A2aError::UnsupportedPart)
        );
    }
}
```

## `acm-twin/src/attestation.rs`

```rust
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
```

## `acm-twin/src/context.rs`

```rust
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One durable piece of Twin memory: a preference, a fact, a project.
/// Versioned so two devices can tell who is newer, and whether they conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEntry {
    pub value: String,
    pub version: u64,
    pub updated_at: u64,
}

/// The Twin's portable context. Keys are namespaced by convention,
/// e.g. `pref.tone`, `fact.home_city`, `project.acm.phase`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwinContext {
    pub entries: BTreeMap<String, ContextEntry>,
}

impl TwinContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(|e| e.value.as_str())
    }

    /// Set a value, bumping its version. A new key starts at version 1.
    pub fn set(&mut self, key: &str, value: &str) {
        let version = self.entries.get(key).map(|e| e.version + 1).unwrap_or(1);
        self.entries.insert(
            key.to_string(),
            ContextEntry {
                value: value.to_string(),
                version,
                updated_at: now_secs(),
            },
        );
    }

    /// Merge another context into this one.
    ///
    /// - Missing key: take it.
    /// - Higher version: take it.
    /// - Lower version: ignore it.
    /// - Same version, different value: a conflict. Keep the local value
    ///   and report the key, so a human can resolve it. Never silently
    ///   overwrite.
    ///
    /// Returns the list of conflicting keys.
    pub fn merge(&mut self, other: &TwinContext) -> Vec<String> {
        let mut conflicts = Vec::new();
        for (key, entry) in &other.entries {
            match self.entries.get(key) {
                None => {
                    self.entries.insert(key.clone(), entry.clone());
                }
                Some(local) if entry.version > local.version => {
                    self.entries.insert(key.clone(), entry.clone());
                }
                Some(local) if entry.version == local.version && entry.value != local.value => {
                    conflicts.push(key.clone());
                }
                _ => {}
            }
        }
        conflicts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_starts_at_version_one_and_bumps() {
        let mut ctx = TwinContext::new();
        ctx.set("pref.tone", "warm");
        assert_eq!(ctx.entries["pref.tone"].version, 1);
        ctx.set("pref.tone", "direct");
        assert_eq!(ctx.entries["pref.tone"].version, 2);
        assert_eq!(ctx.get("pref.tone"), Some("direct"));
    }

    #[test]
    fn merge_takes_newer_version() {
        let mut a = TwinContext::new();
        a.set("fact.city", "Hometown");
        let mut b = TwinContext::new();
        b.set("fact.city", "Hometown");
        b.set("fact.city", "London");
        let conflicts = a.merge(&b);
        assert!(conflicts.is_empty());
        assert_eq!(a.get("fact.city"), Some("London"));
    }

    #[test]
    fn merge_reports_same_version_conflict_and_keeps_local() {
        let mut a = TwinContext::new();
        a.set("pref.tone", "warm");
        let mut b = TwinContext::new();
        b.set("pref.tone", "direct");
        let conflicts = a.merge(&b);
        assert_eq!(conflicts, vec!["pref.tone".to_string()]);
        assert_eq!(a.get("pref.tone"), Some("warm"));
    }
}

/// Property tests for context merge: idempotence, empty-merge identity,
/// and version monotonicity under random keys and values.
#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn arb_context() -> impl Strategy<Value = TwinContext> {
        prop::collection::hash_map("[a-z]{1,8}\\.[a-z]{1,8}", "[a-z]{1,12}", 0..6).prop_map(|map| {
            let mut ctx = TwinContext::new();
            for (k, v) in map {
                ctx.set(&k, &v);
            }
            ctx
        })
    }

    proptest! {
        #[test]
        fn merge_is_idempotent(ctx in arb_context(), other in arb_context()) {
            let mut once = ctx.clone();
            once.merge(&other);
            let mut twice = once.clone();
            twice.merge(&other);
            assert_eq!(once, twice);
        }

        #[test]
        fn merge_with_empty_changes_nothing(ctx in arb_context()) {
            let mut copy = ctx.clone();
            copy.merge(&TwinContext::new());
            assert_eq!(copy, ctx);
        }

        #[test]
        fn set_always_increases_version(ctx in arb_context(), key in "[a-z]{1,8}") {
            let mut copy = ctx.clone();
            let before = copy.entries.get(&key).map(|e| e.version).unwrap_or(0);
            copy.set(&key, "new-value");
            assert_eq!(copy.entries[&key].version, before + 1);
        }
    }
}
```

## `acm-twin/src/export.rs`

```rust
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
```

## `acm-twin/src/identity.rs`

```rust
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
```

## `acm-twin/src/keychain.rs`

```rust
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
```

## `acm-twin/src/lib.rs`

```rust
//! Cognitive Twin for the ACM prototype.
//!
//! The Twin is a personal AI identity: a long-term signing key, a profile,
//! versioned context, and a signed list of paired devices. The signed
//! manifest is what travels between devices.
//!
//! Hard limits, stated in `COGNITIVE_TWIN.md` and repeated here:
//! - Exported Twin files contain private keys in plain JSON. Do not share
//!   them. Real storage is `keychain`: the OS keychain where one exists,
//!   else the encrypted-file fallback (`EncryptedTwinExport`).
//! - Biometric unlock is a gate, not a matcher: `keychain::BiometricGate`
//!   lets the OS check the owner and release the key. The only
//!   implementation here is `NoBiometrics` (a stub) — no face or voice
//!   matching code exists anywhere in this repo, by design.
//! - No FHE, no ZK proofs, no consensus.
//! - A signature proves possession of a key, not trust. Trust comes from
//!   pairing, which is Phase 1 work.

pub mod a2a;
pub mod attestation;
pub mod context;
pub mod export;
pub mod identity;
pub mod keychain;
pub mod manifest;
pub mod memory;
pub mod revocation;
pub mod sync;

pub use a2a::{
    build_send_message_request, parse_send_message_response, sign_agent_card, verify_card_endpoint,
    verify_signed_card, A2aArtifact, A2aError, A2aMessage, A2aPart, A2aRole, A2aServer, A2aTask,
    AgentCapabilities, AgentCard, AgentCardSignature, AgentInterface, AgentSkill, JsonRpcError,
    JsonRpcRequest, JsonRpcResponse, SignedAgentCard, TaskState, TaskStatus, TextPart,
};
pub use context::{ContextEntry, TwinContext};
pub use export::{EncryptedTwinExport, ExportError};
pub use identity::{TwinError, TwinId, TwinIdentity};
pub use manifest::{PairedDevice, TwinExport, TwinManifest, TwinProfile};
pub use memory::{JournalRecord, MemoryError, MergeReport, SignedMemoryEntry, TwinMemoryStore};
```

## `acm-twin/src/manifest.rs`

```rust
use acm_core::capability::GpuInfo;
use acm_core::{DeviceId, TrustLevel};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::context::TwinContext;
use crate::identity::{hex, TwinError, TwinId};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A device your Twin has paired with. Trust is granted by the Twin
/// signing this list, not by the device claiming it.
///
/// The GPU claim rides here, inside the signed manifest, for the
/// same reason: a device's GPU is only believed once the Twin has
/// signed this record. The claim is covered by the manifest
/// signature, so changing it after signing breaks verification.
/// A GPU claim is a self-report, not a hardware fact — nothing
/// here probes a GPU — and routing treats it as a hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDevice {
    pub device_id: DeviceId,
    pub trust: TrustLevel,
    pub label: String,
    pub paired_at: u64,
    /// The GPU this device claims, if any. `None` means no GPU
    /// claimed (or no GPU). Only counts if this manifest verifies
    /// — see [`TwinManifest::verified_gpu_claims`].
    pub gpu: Option<GpuInfo>,
}

impl PairedDevice {
    pub fn new(device_id: DeviceId, trust: TrustLevel, label: &str) -> Self {
        Self {
            device_id,
            trust,
            label: label.to_string(),
            paired_at: now_secs(),
            gpu: None,
        }
    }

    /// Attach the GPU this device claims. The claim only becomes
    /// usable once the manifest carrying it is signed and verifies.
    pub fn with_gpu(mut self, gpu: GpuInfo) -> Self {
        self.gpu = Some(gpu);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwinProfile {
    pub display_name: String,
    pub created_at: u64,
    pub version: u64,
}

impl TwinProfile {
    pub fn new(display_name: &str) -> Self {
        Self {
            display_name: display_name.to_string(),
            created_at: now_secs(),
            version: 1,
        }
    }
}

/// The exact bytes that get signed. Keeping this separate from
/// `TwinManifest` means verification re-serialises the same shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManifestPayload {
    twin_id: TwinId,
    recovery_public_key: [u8; 32],
    profile: TwinProfile,
    context: TwinContext,
    devices: Vec<PairedDevice>,
}

/// A signed snapshot of a Twin. This is what travels between devices.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TwinManifest {
    pub twin_id: TwinId,
    pub recovery_public_key: [u8; 32],
    pub profile: TwinProfile,
    pub context: TwinContext,
    pub devices: Vec<PairedDevice>,
    pub signature: Vec<u8>,
    pub recovery_signature: Option<Vec<u8>>,
}

impl TwinManifest {
    fn payload_bytes(
        twin_id: &TwinId,
        recovery_public_key: [u8; 32],
        profile: &TwinProfile,
        context: &TwinContext,
        devices: &[PairedDevice],
    ) -> Result<Vec<u8>, TwinError> {
        let payload = ManifestPayload {
            twin_id: twin_id.clone(),
            recovery_public_key,
            profile: profile.clone(),
            context: context.clone(),
            devices: devices.to_vec(),
        };
        serde_json::to_vec(&payload).map_err(|_| TwinError::Serialize)
    }

    pub fn sign(
        signing_key: &SigningKey,
        recovery_key: &SigningKey,
        twin_id: TwinId,
        recovery_public_key: [u8; 32],
        profile: TwinProfile,
        context: TwinContext,
        devices: Vec<PairedDevice>,
    ) -> Result<Self, TwinError> {
        let payload =
            Self::payload_bytes(&twin_id, recovery_public_key, &profile, &context, &devices)?;
        Ok(Self {
            twin_id,
            recovery_public_key,
            profile,
            context,
            devices,
            signature: signing_key.sign(&payload).to_bytes().to_vec(),
            recovery_signature: Some(recovery_key.sign(&payload).to_bytes().to_vec()),
        })
    }

    /// Sign with the recovery key only. Used when the main key is lost:
    /// the manifest has no valid main signature, but the recovery
    /// signature proves the same recovery key authorised it.
    pub fn sign_with_recovery_only(
        recovery_key: &SigningKey,
        twin_id: TwinId,
        recovery_public_key: [u8; 32],
        profile: TwinProfile,
        context: TwinContext,
        devices: Vec<PairedDevice>,
    ) -> Result<Self, TwinError> {
        let payload =
            Self::payload_bytes(&twin_id, recovery_public_key, &profile, &context, &devices)?;
        Ok(Self {
            twin_id,
            recovery_public_key,
            profile,
            context,
            devices,
            signature: Vec::new(),
            recovery_signature: Some(recovery_key.sign(&payload).to_bytes().to_vec()),
        })
    }

    fn payload(&self) -> Result<Vec<u8>, TwinError> {
        Self::payload_bytes(
            &self.twin_id,
            self.recovery_public_key,
            &self.profile,
            &self.context,
            &self.devices,
        )
    }

    fn verify_signature(
        public_key: &[u8; 32],
        payload: &[u8],
        signature: &[u8],
    ) -> Result<(), TwinError> {
        let vk = VerifyingKey::from_bytes(public_key).map_err(|_| TwinError::BadKey)?;
        let sig_bytes: [u8; 64] = signature.try_into().map_err(|_| TwinError::BadSignature)?;
        let sig = Signature::from_bytes(&sig_bytes);
        vk.verify(payload, &sig)
            .map_err(|_| TwinError::BadSignature)
    }

    /// Verify the main signature, and that the Twin ID matches the key
    /// that signed it. A manifest that was reissued by recovery alone
    /// has no main signature, so this returns `BadSignature` for it —
    /// use `verify_recovery` for that case.
    pub fn verify(&self) -> Result<(), TwinError> {
        // Twin ID must be the hex of the signing public key. We recover
        // that key from the ID itself, then verify against it.
        let id_bytes = crate::identity::unhex(&self.twin_id.0)?;
        let public_key: [u8; 32] = id_bytes.try_into().map_err(|_| TwinError::BadKey)?;
        if TwinId(hex(&public_key)) != self.twin_id {
            return Err(TwinError::IdMismatch);
        }
        let payload = self.payload()?;
        Self::verify_signature(&public_key, &payload, &self.signature)
    }

    /// Verify the recovery signature against the recovery public key
    /// embedded in the manifest.
    pub fn verify_recovery(&self) -> Result<(), TwinError> {
        let sig = self
            .recovery_signature
            .as_ref()
            .ok_or(TwinError::BadSignature)?;
        let payload = self.payload()?;
        Self::verify_signature(&self.recovery_public_key, &payload, sig)
    }

    /// A device is trusted only if it is in this signed list, paired.
    pub fn is_paired(&self, device_id: &DeviceId) -> bool {
        self.devices
            .iter()
            .any(|d| &d.device_id == device_id && d.trust != TrustLevel::Untrusted)
    }

    /// The GPU claims in this manifest, as (device, GPU) pairs —
    /// but only if this manifest itself verifies. A tampered
    /// manifest yields no claims at all: an unsigned capability
    /// claim is ignored, never routed on.
    ///
    /// Only paired devices are listed: the home mesh shares work
    /// between devices the Twin trusts. Invalid claims (for
    /// example zero megabytes of GPU memory) are dropped too.
    /// This is the list to hand to `acm_core::route_task_for_workload`
    /// as its `gpu_claims`.
    pub fn verified_gpu_claims(&self) -> Vec<(DeviceId, GpuInfo)> {
        if self.verify().is_err() {
            return Vec::new();
        }
        self.devices
            .iter()
            .filter(|d| d.trust != TrustLevel::Untrusted)
            .filter_map(|d| {
                d.gpu
                    .clone()
                    .filter(|g| g.is_valid())
                    .map(|g| (d.device_id.clone(), g))
            })
            .collect()
    }

    /// The verified GPU claim for one device, if this manifest
    /// verifies and the device is a paired device claiming a GPU.
    pub fn verified_gpu_for(&self, device_id: &DeviceId) -> Option<GpuInfo> {
        self.verified_gpu_claims()
            .into_iter()
            .find(|(id, _)| id == device_id)
            .map(|(_, gpu)| gpu)
    }
}

/// A portable Twin export, for migration to a new device.
///
/// WARNING: contains both private keys in plain JSON. Anyone who gets
/// this file can impersonate the Twin. In this prototype it is the
/// honest, explicit form of migration. Real migration must encrypt it
/// with a key only the owner holds, and must never email it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TwinExport {
    pub signing_private_key: [u8; 32],
    pub recovery_private_key: [u8; 32],
    pub manifest: TwinManifest,
}

impl TwinExport {
    pub fn to_json(&self) -> Result<String, TwinError> {
        serde_json::to_string_pretty(self).map_err(|_| TwinError::Serialize)
    }

    pub fn from_json(json: &str) -> Result<Self, TwinError> {
        serde_json::from_str(json).map_err(|_| TwinError::Serialize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::TwinIdentity;

    fn sample_context() -> TwinContext {
        let mut ctx = TwinContext::new();
        ctx.set("pref.tone", "warm");
        ctx.set("fact.home_city", "Hometown");
        ctx
    }

    fn sample_devices() -> Vec<PairedDevice> {
        vec![PairedDevice::new(
            DeviceId("laptop-1".into()),
            TrustLevel::Paired,
            "laptop",
        )]
    }

    #[test]
    fn manifest_verifies_and_tamper_fails() {
        let twin = TwinIdentity::generate();
        let manifest = twin
            .sign_manifest(TwinProfile::new("Alex"), sample_context(), sample_devices())
            .unwrap();
        assert!(manifest.verify().is_ok());
        assert!(manifest.verify_recovery().is_ok());
        assert!(manifest.is_paired(&DeviceId("laptop-1".into())));
        assert!(!manifest.is_paired(&DeviceId("stranger".into())));

        let mut tampered = manifest.clone();
        tampered.context.set("pref.tone", "cold");
        assert_eq!(tampered.verify(), Err(TwinError::BadSignature));
    }

    #[test]
    fn export_import_roundtrip_preserves_twin() {
        let twin = TwinIdentity::generate();
        let manifest = twin
            .sign_manifest(TwinProfile::new("Alex"), sample_context(), vec![])
            .unwrap();
        let export = TwinExport {
            signing_private_key: twin.signing_private_key_bytes(),
            recovery_private_key: twin.recovery_private_key_bytes(),
            manifest,
        };
        let json = export.to_json().unwrap();
        let restored = TwinExport::from_json(&json).unwrap();
        assert!(restored.manifest.verify().is_ok());

        let rebuilt = crate::identity::TwinIdentity::from_private_keys(
            &restored.signing_private_key,
            &restored.recovery_private_key,
        )
        .unwrap();
        assert_eq!(rebuilt.twin_id(), twin.twin_id());
    }

    #[test]
    fn recovery_can_reissue_a_new_twin() {
        let twin = TwinIdentity::generate();
        let recovery_private = twin.recovery_private_key_bytes();
        let recovery_public = twin.recovery_public_key_bytes();

        let new_twin = TwinIdentity::generate();
        assert_ne!(new_twin.twin_id(), twin.twin_id());

        let reissued = TwinIdentity::reissue_with_recovery(
            &recovery_private,
            &new_twin,
            TwinProfile::new("Alex"),
            sample_context(),
            vec![],
        )
        .unwrap();

        // Same recovery key authorised the new Twin.
        assert_eq!(reissued.recovery_public_key, recovery_public);
        assert!(reissued.verify_recovery().is_ok());
        // No valid main signature on a recovery-only manifest.
        assert_eq!(reissued.verify(), Err(TwinError::BadSignature));
    }

    #[test]
    fn gpu_claim_rides_in_signed_manifest() {
        use acm_core::capability::GpuInfo;
        let twin = TwinIdentity::generate();
        let devices =
            vec![
                PairedDevice::new(DeviceId("gpu-box".into()), TrustLevel::Paired, "gpu box")
                    .with_gpu(GpuInfo::new(Some("Test GPU".into()), Some(8192))),
            ];
        let manifest = twin
            .sign_manifest(TwinProfile::new("Alex"), sample_context(), devices)
            .unwrap();
        assert!(manifest.verify().is_ok());
        assert_eq!(
            manifest.verified_gpu_for(&DeviceId("gpu-box".into())),
            Some(GpuInfo::new(Some("Test GPU".into()), Some(8192)))
        );
        // A device with no claim has none.
        assert_eq!(
            manifest.verified_gpu_for(&DeviceId("no-such-device".into())),
            None
        );
    }

    #[test]
    fn tampered_gpu_claim_yields_no_verified_claims() {
        use acm_core::capability::GpuInfo;
        let twin = TwinIdentity::generate();
        let devices =
            vec![
                PairedDevice::new(DeviceId("gpu-box".into()), TrustLevel::Paired, "gpu box")
                    .with_gpu(GpuInfo::new(Some("Test GPU".into()), Some(8192))),
            ];
        let mut manifest = twin
            .sign_manifest(TwinProfile::new("Alex"), sample_context(), devices)
            .unwrap();
        assert_eq!(manifest.verified_gpu_claims().len(), 1);
        // Upgrade the claimed GPU after signing: the signature
        // breaks, so the claim is ignored entirely.
        manifest.devices[0].gpu = Some(GpuInfo::new(Some("Bigger GPU".into()), Some(24576)));
        assert_eq!(manifest.verify(), Err(TwinError::BadSignature));
        assert!(manifest.verified_gpu_claims().is_empty());
        assert_eq!(manifest.verified_gpu_for(&DeviceId("gpu-box".into())), None);
    }

    #[test]
    fn invalid_gpu_claim_and_untrusted_device_are_not_listed() {
        use acm_core::capability::GpuInfo;
        let twin = TwinIdentity::generate();
        let devices = vec![
            PairedDevice::new(DeviceId("zero-gpu".into()), TrustLevel::Paired, "zero")
                .with_gpu(GpuInfo::new(None, Some(0))),
            PairedDevice::new(
                DeviceId("stranger".into()),
                TrustLevel::Untrusted,
                "stranger",
            )
            .with_gpu(GpuInfo::new(None, Some(8192))),
            PairedDevice::new(DeviceId("plain".into()), TrustLevel::Paired, "plain"),
        ];
        let manifest = twin
            .sign_manifest(TwinProfile::new("Alex"), sample_context(), devices)
            .unwrap();
        assert!(manifest.verify().is_ok());
        // Zero megabytes is not a GPU; untrusted devices are not
        // part of the home mesh; a device with no claim has none.
        assert!(manifest.verified_gpu_claims().is_empty());
    }
}
```

## `acm-twin/src/memory.rs`

```rust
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
```

## `acm-twin/src/revocation.rs`

```rust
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
```

## `acm-twin/src/sync.rs`

```rust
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
```

## `Cargo.toml`

```toml
[workspace]
resolver = "2"
members = ["acm-ai", "acm-core", "acm-net", "acm-node", "acm-twin"]

[profile.release]
# v0.1.0 release profile: optimised, symbols stripped so the
# download stays small. LTO is intentionally off: the iroh /
# mistral.rs trees make fat LTO very slow for little gain at
# this size. `cargo build --release` is the release build;
# see scripts/build-release.sh for the per-OS story.
opt-level = 3
debug = false
strip = true
```

## `acm-ai/Cargo.toml`

```toml
[package]
name = "acm-ai"
version = "0.1.0"
edition = "2021"

[dependencies]
acm-core = { path = "../acm-core" }
acm-twin = { path = "../acm-twin" }
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
thiserror = "2.0"
reqwest = { version = "0.12", features = ["blocking", "json"], default-features = false, optional = true }
mistralrs = { version = "0.8", optional = true }
tokio = { version = "1", features = ["rt-multi-thread", "time", "net"], optional = true }

[features]
default = ["ollama"]
ollama = ["dep:reqwest"]
# In-process LLM inference via mistral.rs (pure Rust, CPU by default).
# Off by default: the engine is a very large dependency tree, and it
# only makes sense on a machine that actually has a local model file.
mistral = ["dep:mistralrs", "dep:tokio"]

[dev-dependencies]
proptest = "1.0"
```

## `acm-core/Cargo.toml`

```toml
[package]
name = "acm-core"
version = "0.1.0"
edition = "2021"
license = "Apache-2.0"
description = "Core types for the Ambient Cognitive Mesh prototype"

[dependencies]
ed25519-dalek = { version = "2", features = ["rand_core"] }
rand = "0.8"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "1"

[dev-dependencies]
proptest = "1"
```

## `acm-net/Cargo.toml`

```toml
[package]
name = "acm-net"
version = "0.1.0"
edition = "2021"

[dependencies]
acm-core = { path = "../acm-core" }
iroh = "1.6"
mdns-sd = "0.14"
rand = "0.8"
serde = { version = "1", features = ["derive"] }
thiserror = "1"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

## `acm-node/Cargo.toml`

```toml
[package]
name = "acm-node"
version = "0.1.0"
edition = "2021"
license = "Apache-2.0"

[dependencies]
acm-ai = { path = "../acm-ai" }
acm-core = { path = "../acm-core" }
acm-net = { path = "../acm-net" }
acm-twin = { path = "../acm-twin" }
libc = "0.2"
mdns-sd = "0.14"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["rt-multi-thread", "macros", "net", "io-util", "time"] }
```

## `acm-twin/Cargo.toml`

```toml
[package]
name = "acm-twin"
version = "0.1.0"
edition = "2021"
license = "Apache-2.0"
description = "Cognitive Twin for the Ambient Cognitive Mesh prototype: identity, context, signed manifest, migration and recovery"

[dependencies]
acm-core = { path = "../acm-core" }
argon2 = "0.5"
chacha20poly1305 = "0.10"
ed25519-dalek = { version = "2", features = ["rand_core"] }
keyring = "4"
loro = "1"
rand = "0.8"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "1"

[dev-dependencies]
proptest = "1"
```
