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
