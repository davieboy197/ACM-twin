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
