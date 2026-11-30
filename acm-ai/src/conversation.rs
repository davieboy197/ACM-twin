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
