# Example: the assistant remembers a favourite colour

## The question

A coding agent is asked to run a local AI assistant that
remembers what the user told it — and to prove the memory
came back on the next turn, with the private turn still
routed by the Twin first.

## With the Rust API

```rust
use acm_ai::{Assistant, LocalBackend};
use acm_core::task::Sensitivity;

let mut assistant = Assistant::new();
let turn = assistant.turn(
    "My favourite colour is blue.",
    "turn-1",
    Sensitivity::Private, // private by default for anything carrying memory
    &devices,
    &LocalBackend,        // deterministic, no model — for tests and demos
)?;
// The exchange is stored as a memory.
assert_eq!(assistant.memory.len(), 1);

let turn2 = assistant.turn(
    "What is my favourite colour?",
    "turn-2",
    Sensitivity::Private,
    &devices,
    &LocalBackend,
)?;
// The follow-up retrieved the memory and answered from it.
assert!(turn2.answer.contains("blue"));
assert!(!turn2.memories_used.is_empty());
assert_eq!(turn2.device.0, "desktop"); // a paired device, never the stranger
```

## What happens inside one turn

1. The user message joins the conversation history
   (`Conversation::add_user`; `build_prompt` renders
   `User:` / `Assistant:` lines).
2. Relevant memories are retrieved from the `MemoryStore`
   by cosine similarity and prepended verbatim by
   `ask_with_memory` — the returned prompt always contains
   the retrieved memories, so the answer is grounded in
   them.
3. The AI task is routed by the Twin **before** any prompt
   reaches a backend (`run_ai_task`). A private turn with
   only untrusted devices is an error, not a leak — and the
   turn stores nothing from an answer that never happened.
4. The answer joins the history and the whole exchange is
   stored as a memory, so a later turn can retrieve it.

## With a real local model

Swap the backend — nothing else changes:

```rust
use acm_ai::OllamaBackend;

let backend = OllamaBackend::local("qwen2.5:1.5b");
// A bigger model, if the machine can hold it:
// let backend = OllamaBackend::local("llama3:8b");
```

If Ollama is not running, the backend returns
`AiError::Unavailable`. There is no cloud fallback anywhere
in this flow — the turn fails cleanly instead.

## What the agent must remember

- Memory is in-memory only: everything is forgotten when
  the process exits. Do not promise persistence.
- With `LocalBackend`, embeddings are 8-dimension hash
  vectors — good enough to rank a clearly relevant memory
  first in tests, not serious semantic search. Real
  embeddings need Ollama's `nomic-embed-text`.
- The assistant is the layer in front of a local model,
  not a model. Its capacity is whatever model is running.
