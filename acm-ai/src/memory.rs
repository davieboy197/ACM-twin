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
