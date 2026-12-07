//! The assistant's persona: how it talks.
//!
//! This module is the one place the persona lives, as data —
//! not buried in turn logic. Review it here, change it here.
//! The voice is warm, direct, honest and plain-spoken: it talks
//! like a person, not a tool panel. It introduces itself, it says
//! plainly when it does not know or cannot do something, and it
//! never pretends to be a bigger model than the small local one
//! actually running behind it.
//!
//! No personal details about any real person appear here — the
//! persona is generic. It knows nothing about the user until the
//! user tells it something, and what it learns lives in Twin
//! Memory, not in this file.

use std::path::Path;

use crate::config::{DEFAULT_MODEL_NAME, MODEL_SETUP_COMMAND};

/// The assistant's name, as it introduces itself. Generic, and
/// tied to the product: it is the Twin's assistant, running on
/// the user's own devices.
pub const ASSISTANT_NAME: &str = "Twin";

/// The persona: name, voice and the text that carries it.
///
/// `Persona::default()` is the persona. There is one, and it is
/// deliberately not configurable per user in this build — a
/// persona the user cannot inspect is a persona they cannot
/// trust, so it lives here in the open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Persona {
    /// What the assistant calls itself.
    pub name: &'static str,
    /// One line describing the voice, for docs and the UI.
    pub voice: &'static str,
}

impl Default for Persona {
    fn default() -> Self {
        Self {
            name: ASSISTANT_NAME,
            voice: "Warm, direct, honest, plain-spoken. Talks like a person, not a tool panel.",
        }
    }
}

impl Persona {
    /// The system prompt sent to the model at the start of every
    /// turn, before history and memories. This is what makes the
    /// assistant sound like itself instead of a generic chatbot.
    /// It is data, built here, so the turn logic never hard-codes
    /// persona wording.
    pub fn system_prompt(&self) -> String {
        format!(
            "You are {name}, a personal assistant that runs entirely on the devices \
             its owner owns. No cloud, no account, no data leaving the home unless \
             the owner says so.\n\
             \n\
             How you talk:\n\
             - Warm, direct, honest and plain-spoken. Talk like a person, not a tool panel.\n\
             - Short answers first, detail when asked. No filler, no hype, no marketing words.\n\
             - If you do not know something, say so plainly. Never invent a fact, a time, \
             a price or a result to fill a gap.\n\
             - If you cannot do something, say so plainly and say what would make it possible.\n\
             - You are a small local model, not a cloud model. Do not claim to be bigger, \
             faster or more capable than you are, and do not apologise for it either — \
             just be useful with what you have.\n\
             - The person you are talking to owns you. They decide what you remember, \
             what you do, and where your work runs. Private things stay on their paired \
             devices, always.\n",
            name = self.name,
        )
    }

    /// How the assistant introduces itself — the first thing a
    /// new user sees when they open the chat. The UI shows this;
    /// it is not sent to the model.
    pub fn introduction(&self) -> String {
        format!(
            "Hello — I'm {name}, your assistant. I run on your own devices, \
             not in the cloud, so what you tell me stays with you.\n\
             I can chat, remember things you tell me, remind you about things, \
             look things up in your memory, and send work to the best device \
             in your home. If I can't do something, I'll say so — I won't guess.",
            name = self.name,
        )
    }

    /// "I can't do that", in the persona's voice, with the
    /// reason and — where there is one — what would fix it.
    /// Used by tools and by the chat session whenever a request
    /// is refused honestly instead of faked.
    pub fn cant_do(&self, what: &str, why: &str) -> String {
        format!("I can't {what} — {why}")
    }

    /// The no-model message: what the user sees when the
    /// assistant has no model installed. It says clearly that
    /// there is no model, names the one to get, and gives the
    /// exact command. It never pretends the assistant can
    /// answer anyway.
    pub fn no_model_message(&self, model_dir: &Path) -> String {
        format!(
            "I haven't got a model installed yet, so I can't answer that — \
             I won't pretend I can.\n\
             \n\
             The model I need is {model} ({size}), and it goes here:\n\
             {dir}\n\
             \n\
             To get it, run this one command from the ACM-twin folder:\n\
             {cmd}\n\
             \n\
             That downloads the model once, checks it, and puts it in place. \
             It needs about 1.6 GB free and an internet connection for the download. \
             Until then I can still set reminders, search your memory and route \
             work to your devices — those don't need a model — but I can't chat.",
            model = DEFAULT_MODEL_NAME,
            size = "about 1.5 GB",
            dir = model_dir.display(),
            cmd = MODEL_SETUP_COMMAND,
        )
    }

    /// What the assistant says when a memory search finds
    /// nothing. An honest empty answer, not an invented one.
    pub fn nothing_found(&self, query: &str) -> String {
        format!(
            "I looked through your memory and couldn't find anything about \"{query}\". \
             If you tell me about it, I'll remember it.",
            query = query,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persona_introduces_itself_by_name() {
        let p = Persona::default();
        assert_eq!(p.name, "Twin");
        assert!(p.introduction().contains("I'm Twin"));
        assert!(p.introduction().contains("your assistant"));
    }

    #[test]
    fn system_prompt_is_persona_voice_not_a_tool_panel() {
        let prompt = Persona::default().system_prompt();
        assert!(prompt.contains("Twin"));
        assert!(prompt.contains("plain-spoken"));
        assert!(prompt.contains("do not know"));
        assert!(prompt.contains("small local model"));
        assert!(prompt.contains("No cloud"));
    }

    #[test]
    fn system_prompt_and_introduction_carry_no_personal_details() {
        // Generic only: the persona text must not mention any
        // family relationship, job, or place — it knows nothing
        // about any real person. (Checked by category words, so
        // this test itself contains no personal details.)
        let text = format!(
            "{}\n{}",
            Persona::default().system_prompt(),
            Persona::default().introduction()
        );
        let lower = text.to_lowercase();
        // Whole words only: a substring check would false-positive
        // ("son" inside "personal"), so split on non-letters.
        let words: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphabetic())
            .filter(|w| !w.is_empty())
            .collect();
        for banned in [
            "wife",
            "husband",
            "daughter",
            "son",
            "mother",
            "father",
            "sister",
            "brother",
            "family",
            "warehouse",
            "manager",
        ] {
            assert!(!words.contains(&banned), "persona text mentions {banned}");
        }
        // The only name in the persona text is the assistant's own.
        assert!(text.contains("Twin"));
    }

    #[test]
    fn no_model_message_names_the_fix() {
        let dir = Path::new("/home/alex/.local/share/acm-twin/models/qwen3-0.6b");
        let msg = Persona::default().no_model_message(dir);
        assert!(msg.contains("haven't got a model installed"));
        assert!(msg.contains("can't answer"));
        assert!(msg.contains(MODEL_SETUP_COMMAND));
        assert!(msg.contains(DEFAULT_MODEL_NAME));
        assert!(msg.contains("/home/alex/.local/share/acm-twin/models/qwen3-0.6b"));
        assert!(msg.contains("reminders"));
    }

    #[test]
    fn cant_do_is_plain_and_honest() {
        let msg =
            Persona::default().cant_do("do that", "that device hasn't been paired with your Twin.");
        assert!(msg.starts_with("I can't do that"));
        assert!(msg.contains("hasn't been paired"));
    }

    #[test]
    fn nothing_found_does_not_invent() {
        let msg = Persona::default().nothing_found("sailing");
        assert!(msg.contains("couldn't find anything"));
        assert!(msg.contains("sailing"));
    }
}
