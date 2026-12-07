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
