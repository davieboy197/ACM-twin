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
