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
