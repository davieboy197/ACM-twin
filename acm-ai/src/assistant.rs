use acm_core::device::DeviceId;
use acm_core::self_resolve::TaskCheckpoint;
use acm_core::task::{KnownDevice, Sensitivity};

use crate::backend::AiBackend;
use crate::conversation::Conversation;
use crate::memory::{ask_with_memory, MemoryStore};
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
        self.conversation.add_user(user_message);

        // RAG: memories relevant to this message, prepended as context.
        let (rag_prompt, memories_used) =
            ask_with_memory(user_message, &self.memory, backend).map_err(AiTaskError::Backend)?;
        let history = self.conversation.build_prompt();
        let full_prompt = format!("{rag_prompt}\n\nConversation:\n{history}");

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
        })
    }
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
}
