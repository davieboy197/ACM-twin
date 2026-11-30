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
//!
//! What this is NOT: a model, a cloud API, or a RAG system.
//! It is the gate in front of a local model. Bring your own model
//! (Ollama), or use the local backend for tests and demos.

pub mod backend;
pub mod local;
pub mod task;

#[cfg(feature = "ollama")]
pub mod ollama;

pub use backend::{AiBackend, AiError};
pub use local::LocalBackend;
pub use task::{run_ai_task, AiKind, AiResult, AiTask, AiTaskError};

#[cfg(feature = "ollama")]
pub use ollama::OllamaBackend;
