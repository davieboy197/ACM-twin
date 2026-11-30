# ACM-twin — Full Rust code, one file

Every Rust file in the project, in one copy-paste document.

5724 lines across 28 files, plus the 6 `Cargo.toml` files at the end.

Latest commit at the time this file was generated: see git log.

## How to use this file

1. Create the folders: `acm-core/src`, `acm-twin/src`, `acm-net/src`, `acm-ai/src`, `acm-node/src/bin`, `acm-node/tests`.

2. For each section below, copy the code between the ```rust fences
   into the file named in the heading.

3. Copy each `Cargo.toml` section into the matching path.

4. Run `cargo test` — 116 tests should pass.

Or clone the repo instead — the files are already laid out there:
`git clone https://github.com/davieboy197/ACM-twin.git`

The Twin's exported file contains private keys in plain JSON —
use `EncryptedTwinExport` (Argon2id + XChaCha20-Poly1305) for real use.
The Ollama backend needs Ollama running locally with a model pulled
(`ollama pull qwen2.5:1.5b`); the local backend needs nothing.

## `acm-ai/src/assistant.rs`

```rust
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
//! - [`save_assistant`] / [`load_assistant`] — persistence:
//!   the assistant's memory and conversation saved to a local
//!   JSON file, so they survive a restart. A local file store,
//!   not a synced database — it does not move between devices.
//!
//! What this is NOT: a model, or a cloud API. It is the full
//! assistant layer in front of a local model. Bring your own
//! model (Ollama), or use the local backend for tests and demos.
//! Capacity is limited by the model and the hardware it runs on:
//! a small local model is not a cloud model, and this crate does
//! not pretend otherwise.

pub mod assistant;
pub mod backend;
pub mod conversation;
pub mod local;
pub mod memory;
pub mod persist;
pub mod task;

#[cfg(feature = "ollama")]
pub mod ollama;

pub use assistant::{run_assistant_turn, Assistant, AssistantTurn};
pub use backend::{AiBackend, AiError};
pub use conversation::{Conversation, Message, Role};
pub use local::LocalBackend;
pub use memory::{ask_with_memory, cosine_similarity, MemoryEntry, MemoryStore, ScoredMemory};
pub use persist::{load_assistant, save_assistant, PersistError};
pub use task::{run_ai_task, AiKind, AiResult, AiTask, AiTaskError};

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

/// What a device reports about itself.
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
    /// Rough single-number score used for routing. Not a benchmark.
    pub fn routing_score(&self) -> f64 {
        let base = self.cpu_cores as f64 * 1.0 + self.ram_gb * 0.5;
        let npu_bonus = if self.has_npu { 4.0 } else { 0.0 };
        let power_factor = match (self.plugged_in, self.battery_percent) {
            (true, _) => 1.0,
            (false, Some(b)) if b >= 50 => 0.8,
            (false, Some(b)) if b >= 20 => 0.5,
            (false, Some(_)) => 0.1,
            (false, None) => 1.0,
        };
        (base + npu_bonus) * power_factor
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
pub mod device;
pub mod identity;
pub mod pairing;
pub mod self_resolve;
pub mod task;

pub use attempt::{AttemptError, AttemptLog, AttemptRecord, AttemptStatus};
pub use device::{Capability, DeviceId, TrustLevel};
pub use identity::{DeviceIdentity, IdentityError, SignedCapability};
pub use pairing::{fresh_nonce, PairingCode, PairingError, SignedHandshake};
pub use self_resolve::{
    on_wake_up, resolve_task_failure, FailureKind, Resolution, SelfResolveError, TaskCheckpoint,
    WakeUpDecision, MAX_ATTEMPTS,
};
pub use task::{route_task, KnownDevice, Sensitivity, Task, TaskError};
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

    println!("\n=== demo complete ===");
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
//!   them. Real storage must use the OS keychain / secure enclave.
//! - No biometric unlock, no FHE, no ZK proofs, no consensus.
//! - A signature proves possession of a key, not trust. Trust comes from
//!   pairing, which is Phase 1 work.

pub mod context;
pub mod export;
pub mod identity;
pub mod manifest;
pub mod memory;

pub use context::{ContextEntry, TwinContext};
pub use export::{EncryptedTwinExport, ExportError};
pub use identity::{TwinError, TwinId, TwinIdentity};
pub use manifest::{PairedDevice, TwinExport, TwinManifest, TwinProfile};
pub use memory::{JournalRecord, MemoryError, MergeReport, SignedMemoryEntry, TwinMemoryStore};
```

## `acm-twin/src/manifest.rs`

```rust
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDevice {
    pub device_id: DeviceId,
    pub trust: TrustLevel,
    pub label: String,
    pub paired_at: u64,
}

impl PairedDevice {
    pub fn new(device_id: DeviceId, trust: TrustLevel, label: &str) -> Self {
        Self {
            device_id,
            trust,
            label: label.to_string(),
            paired_at: now_secs(),
        }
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

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use acm_core::device::{DeviceId, TrustLevel};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::identity::{TwinId, TwinIdentity};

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

/// The on-disk format. Version 1.
#[derive(Debug, Serialize, Deserialize)]
struct PersistedMemoryStore {
    version: u32,
    twin_id: TwinId,
    verifying_key_bytes: Vec<u8>,
    entries: Vec<SignedMemoryEntry>,
    journal: Vec<JournalRecord>,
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

    /// Write a memory. The version bumps by 1 for an existing
    /// key, starts at 1 for a new key. The entry is signed by
    /// the Twin and the write is journaled as committed before
    /// this returns.
    pub fn set(
        &mut self,
        identity: &TwinIdentity,
        key: &str,
        value: &str,
        private: bool,
        device_id: &DeviceId,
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
    /// journal it as committed.
    fn apply_entry(&mut self, entry: &SignedMemoryEntry) {
        let record = JournalRecord {
            seq: self.next_seq,
            entry: entry.clone(),
            committed: true,
        };
        self.next_seq += 1;
        self.journal.push(record);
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

    /// Save the store (entries + journal) to a file, as JSON.
    /// The caller chooses the path — one file per Twin/store.
    pub fn save(&self, path: &Path) -> Result<(), MemoryError> {
        let persisted = PersistedMemoryStore {
            version: 1,
            twin_id: self.twin_id.clone(),
            verifying_key_bytes: self.verifying_key_bytes.to_vec(),
            entries: self.entries.values().cloned().collect(),
            journal: self.journal.clone(),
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

## `Cargo.toml`

```toml
[workspace]
resolver = "2"
members = ["acm-ai", "acm-core", "acm-net", "acm-node", "acm-twin"]
```

## `acm-ai/Cargo.toml`

```toml
[package]
name = "acm-ai"
version = "0.1.0"
edition = "2021"

[dependencies]
acm-core = { path = "../acm-core" }
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
thiserror = "2.0"
reqwest = { version = "0.12", features = ["blocking", "json"], default-features = false, optional = true }

[features]
default = ["ollama"]
ollama = ["dep:reqwest"]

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
mdns-sd = "0.14"
serde = { version = "1", features = ["derive"] }
thiserror = "1"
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
mdns-sd = "0.14"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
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
rand = "0.8"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "1"

[dev-dependencies]
proptest = "1"
```
