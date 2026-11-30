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
