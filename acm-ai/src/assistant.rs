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
