//! The chat session: the thin seam the UI calls.
//!
//! This is the complete assistant in one object, for the UI
//! member (workstream 2) to call through a node endpoint. It
//! owns the [`Assistant`], the [`Persona`], the resolved
//! backend, the known devices, and — when the caller provides
//! them — the Twin identity and signed Twin Memory store.
//!
//! One call, [`ChatSession::chat`], does the whole turn:
//! 1. Tool intents are checked first, and they work with no
//!    model installed — reminders, memory search and routing
//!    do not need a model. A chat message with no model is
//!    refused with the no-model message, never answered as if
//!    a model were there.
//! 2. Past summaries are recalled from Twin Memory and loaded
//!    into context, so the assistant remembers the user across
//!    sessions — not just within one conversation.
//! 3. The turn runs with the persona's system prompt in front
//!    of it, routed by the Twin's rules first.
//! 4. The finished turn is summarised into a signed Twin
//!    Memory entry (when a Twin is attached), and the
//!    conversation + memory are saved to the state file (when
//!    one is set), so a restart resumes where it left off.
//! 5. Due reminders are surfaced in the reply.
//!
//! Nothing here edits `acm-node`: the director wires the UI
//! endpoint to this API after both land. Existing public
//! signatures in `acm-ai` are untouched — this module only
//! adds new ones.
//!
//! # What this is not
//!
//! The session does not run work on other devices itself, does
//! not send OS notifications for reminders, and does not sync
//! state between devices — the state file is local to one
//! device, and Twin Memory sync is the transport's job. All of
//! that is stated in `MODEL.md`.

use std::path::PathBuf;

use acm_core::capability::WorkloadKind;
use acm_core::device::{DeviceId, TrustLevel};
use acm_core::task::{KnownDevice, Sensitivity};
use acm_twin::memory::{MergeReport, TwinMemoryStore};
use acm_twin::TwinIdentity;
use thiserror::Error;

use crate::assistant::{Assistant, AssistantTurn};
use crate::backend::{AiBackend, AiError};
use crate::config::{AiConfig, BackendChoice};
use crate::conversation::Conversation;
use crate::persist::{load_assistant, save_assistant, PersistError};
use crate::persona::Persona;
use crate::summarise::{load_past_summaries, past_context_block, TurnSummariser};
use crate::task::AiTaskError;
use crate::tools::{
    create_reminder, list_due_reminders, now_secs, route_work, search_twin_memory, ToolError,
    ToolGate,
};

/// Errors from a chat turn. The no-model case is its own
/// variant so the UI can show the full fix, not a generic
/// error line.
#[derive(Debug, Error)]
pub enum ChatError {
    /// No model is installed. The message is the full text to
    /// show the user — what is missing and the one command
    /// that fixes it. Not a log line.
    #[error("{0}")]
    NoModel(String),
    #[error("AI backend failed: {0}")]
    Backend(#[from] AiError),
    #[error("AI task failed: {0}")]
    Routing(#[from] AiTaskError),
    #[error("tool failed: {0}")]
    Tool(#[from] ToolError),
}

/// One message to the assistant.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    /// What the user said.
    pub message: String,
    /// Unique id for this turn, used for the checkpoint and the
    /// Twin Memory summary key. Use a fresh id per turn.
    pub task_id: String,
    /// The Twin rule for this turn. `Private` is the default
    /// for anything carrying the user's memory.
    pub sensitivity: Sensitivity,
}

impl ChatRequest {
    pub fn new(message: &str, task_id: &str, sensitivity: Sensitivity) -> Self {
        Self {
            message: message.to_string(),
            task_id: task_id.to_string(),
            sensitivity,
        }
    }

    /// A private turn — the default for personal chat.
    pub fn private(message: &str, task_id: &str) -> Self {
        Self::new(message, task_id, Sensitivity::Private)
    }
}

/// The result of one chat turn, for the UI to render.
#[derive(Debug, Clone)]
pub struct ChatReply {
    /// The answer to show the user.
    pub answer: String,
    /// The device the model turn ran on, if it was a model turn.
    /// `None` for tool-only turns, which run locally.
    pub device: Option<DeviceId>,
    /// Local memory texts the answer was grounded in.
    pub memories_used: Vec<String>,
    /// Past Twin Memory summaries loaded into context.
    pub past_summaries_used: Vec<String>,
    /// Tools used this turn, by name (`reminder`, `memory_search`,
    /// `route_work`). Empty for a plain model turn.
    pub tools_used: Vec<String>,
    /// The Twin Memory merge report for this turn's summary, if
    /// one was recorded. `None` means no Twin is attached, or
    /// the turn had no content to summarise.
    pub summary_report: Option<MergeReport>,
    /// Due reminders surfaced with this turn, if any.
    pub due_reminders: Vec<String>,
}

/// What the user asked for, when the message is a tool call
/// rather than chat. Parsed by [`parse_tool_intent`] — small,
/// explicit patterns, no model involved. Anything it does not
/// recognise is chat, not a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolIntent {
    /// "remind me to <text> in <N> minutes/hours".
    CreateReminder { text: String, due_in_secs: u64 },
    /// "remind me to ..." without a time the parser can read.
    UnparseableReminder { text: String },
    /// "what reminders are due" / "any reminders due".
    ListDueReminders,
    /// "what reminders do I have?" / "list my reminders" —
    /// all pending reminders, not just the due ones.
    ListReminders,
    /// "what do you remember about me?" with no topic — list
    /// everything Twin Memory holds, instead of searching for
    /// the word "me".
    ListMemories,
    /// "what did I say about X" / "search my memory for X".
    SearchMemory { query: String },
    /// "run X" / "which device should run X".
    RouteWork {
        description: String,
        sensitivity: Sensitivity,
        workload: WorkloadKind,
    },
}

/// Parse a duration like `30 minutes` or `2 hours` at the end
/// of a reminder request. Returns seconds, or `None` when the
/// text has no duration the parser understands. Minutes and
/// hours only — "tomorrow" and dates are not parsed, and the
/// caller says so honestly instead of guessing.
fn parse_duration_secs(text: &str) -> Option<u64> {
    let lower = text.to_lowercase();
    // Find " in <n> minute(s)/hour(s)" at the end.
    let marker = lower.rfind(" in ")?;
    let tail = lower[marker + 4..].trim();
    let mut parts = tail.split_whitespace();
    let n: u64 = parts.next()?.parse().ok()?;
    let unit = parts.next().unwrap_or("");
    match unit {
        "minute" | "minutes" | "min" | "mins" => Some(n * 60),
        "hour" | "hours" | "hr" | "hrs" => Some(n * 3600),
        _ => None,
    }
}

/// Parse a time like `18:00` at the end of a reminder request.
/// Returns seconds from `now` until that time today, or tomorrow
/// if it has passed. `None` when the text has no valid time at
/// the end — a trailing word after the time is not a time.
fn parse_absolute_secs(text: &str, now: u64) -> Option<u64> {
    let marker = text.rfind(" at ")?;
    let time = text[marker + 4..]
        .trim()
        .trim_end_matches(['.', '?'])
        .trim();
    let (h, m) = time.split_once(':')?;
    let h: u64 = h.trim().parse().ok()?;
    let m: u64 = m.trim().parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    // Nothing but the time may follow it: "18:00 tomorrow" is
    // not a time this parser understands.
    if time.chars().any(|c| !(c.is_ascii_digit() || c == ':')) {
        return None;
    }
    let day_start = now - (now % 86_400);
    let mut due = day_start + h * 3600 + m * 60;
    if due <= now {
        due += 86_400; // tomorrow
    }
    Some(due - now)
}

/// Parse a user message into a tool intent, if it is one.
/// Returns `None` for ordinary chat. `now` is the current Unix
/// time, used only for "at HH:MM" reminders.
pub fn parse_tool_intent_at(message: &str, now: u64) -> Option<ToolIntent> {
    let trimmed = message.trim();
    let lower = trimmed.to_lowercase();

    // "remind me to ..." may appear anywhere in the message —
    // a greeting or a lead-in before it must not stop the tool
    // from firing ("Quick one: remind me to ... in 10 minutes").
    if let Some(idx) = lower.find("remind me to ") {
        let after = idx + "remind me to ".len();
        let rest = &lower[after..];
        // Keep the user's original casing for the reminder text:
        // `rest` is lowercased, so cut the text out of `original`
        // at the same byte offset (ASCII " in " / " at " marker).
        let original = &trimmed[after..];
        if let Some(secs) = parse_duration_secs(rest) {
            let cut = rest.rfind(" in ").unwrap();
            let text = original.get(..cut).unwrap_or(original).trim();
            return Some(ToolIntent::CreateReminder {
                text: text.to_string(),
                due_in_secs: secs,
            });
        }
        if let Some(secs) = parse_absolute_secs(rest, now) {
            let cut = rest.rfind(" at ").unwrap();
            let text = original.get(..cut).unwrap_or(original).trim();
            return Some(ToolIntent::CreateReminder {
                text: text.to_string(),
                due_in_secs: secs,
            });
        }
        return Some(ToolIntent::UnparseableReminder {
            text: original.trim().to_string(),
        });
    }

    if lower.contains("reminder") {
        if lower.contains("due") {
            return Some(ToolIntent::ListDueReminders);
        }
        if lower.contains("have i")
            || lower.contains("do i have")
            || lower.contains("my reminders")
            || lower.contains("any")
            || lower.contains("list")
            || lower.contains("show")
            || lower.contains("what")
        {
            return Some(ToolIntent::ListReminders);
        }
    }

    // A bare "what do you remember about me?" — no topic — lists
    // everything, instead of searching Twin Memory for the word
    // "me" and finding nothing.
    let bare = lower.trim_end_matches(['.', '?']).trim();
    if matches!(
        bare,
        "what do you remember about me"
            | "what do you remember"
            | "what did i tell you"
            | "do you remember"
    ) {
        return Some(ToolIntent::ListMemories);
    }

    for prefix in [
        "what did i say about ",
        "what do you remember about ",
        "search my memory for ",
        "do you remember ",
        "look up ",
    ] {
        if let Some(query) = lower.strip_prefix(prefix) {
            let query = query.trim().trim_end_matches(['.', '?']).trim();
            if !query.is_empty() {
                return Some(ToolIntent::SearchMemory {
                    query: query.to_string(),
                });
            }
        }
    }

    for prefix in ["which device should run ", "run ", "route "] {
        if let Some(desc) = lower.strip_prefix(prefix) {
            let desc = desc.trim().trim_end_matches(['.', '?']).trim();
            if desc.is_empty() {
                continue;
            }
            let sensitivity = if desc.contains("public") {
                Sensitivity::Public
            } else {
                Sensitivity::Private
            };
            let workload = if desc.contains("model")
                || desc.contains("summar")
                || desc.contains("generat")
                || desc.contains(" ai ")
                || desc.starts_with("ai ")
            {
                WorkloadKind::Model
            } else {
                WorkloadKind::Background
            };
            return Some(ToolIntent::RouteWork {
                description: desc.to_string(),
                sensitivity,
                workload,
            });
        }
    }

    None
}

/// Parse a user message into a tool intent, if it is one.
/// Returns `None` for ordinary chat.
pub fn parse_tool_intent(message: &str) -> Option<ToolIntent> {
    parse_tool_intent_at(message, now_secs())
}

/// The complete assistant session. See the module docs.
pub struct ChatSession {
    assistant: Assistant,
    persona: Persona,
    config: AiConfig,
    backend: Option<Box<dyn AiBackend + Send>>,
    backend_choice: BackendChoice,
    devices: Vec<KnownDevice>,
    device_id: DeviceId,
    gate: ToolGate,
    twin: Option<(TwinIdentity, TwinMemoryStore)>,
    state_path: Option<PathBuf>,
    last_persist_error: Option<String>,
}

impl ChatSession {
    /// Build a session: resolve the backend from `config` and
    /// build it. A missing model is not an error here — the
    /// session starts in no-model mode, and [`ChatSession::chat`]
    /// refuses chat turns with the fix until a model is
    /// installed. Tools still work.
    pub fn new(
        config: AiConfig,
        devices: Vec<KnownDevice>,
        device_id: DeviceId,
    ) -> Result<Self, AiError> {
        let choice = config.resolve();
        let backend = config.build_backend(&choice)?;
        let gate = ToolGate::new(device_id.clone(), TrustLevel::Paired);
        Ok(Self {
            assistant: Assistant::new(),
            persona: Persona::default(),
            config,
            backend,
            backend_choice: choice,
            devices,
            device_id,
            gate,
            twin: None,
            state_path: None,
            last_persist_error: None,
        })
    }

    /// Attach the Twin identity and signed memory store. Turns
    /// are then summarised into signed entries, past summaries
    /// are recalled into context, and reminders live in the
    /// real store. Without a Twin, the session still chats —
    /// it just has no memory across sessions.
    pub fn with_twin(mut self, identity: TwinIdentity, store: TwinMemoryStore) -> Self {
        self.twin = Some((identity, store));
        self
    }

    /// Set the local state file (conversation + memory). Saved
    /// after every turn; loaded by [`ChatSession::restore_state`].
    /// One file per Twin, on one device — it does not sync.
    pub fn with_state_path(mut self, path: PathBuf) -> Self {
        self.state_path = Some(path);
        self
    }

    /// The persona, for the UI to show or quote.
    pub fn persona(&self) -> &Persona {
        &self.persona
    }

    /// What backend was resolved — mistral, ollama, local, or
    /// no model. The UI can show this; it never changes
    /// silently mid-session.
    pub fn backend_choice(&self) -> &BackendChoice {
        &self.backend_choice
    }

    /// Whether a real backend is available for chat turns.
    pub fn has_model(&self) -> bool {
        self.backend.is_some()
    }

    /// The assistant's greeting: introduction, plus the
    /// no-model message when no model is installed. The UI
    /// shows this when the chat opens.
    pub fn greeting(&self) -> String {
        let intro = self.persona.introduction();
        match &self.backend_choice {
            BackendChoice::NoModel { message } => format!("{intro}\n\n{message}"),
            _ => intro,
        }
    }

    /// The last state-save error, if saving after a turn
    /// failed. A failed save never fails the turn — the turn
    /// stands, and the error is here for the UI to surface.
    pub fn last_persist_error(&self) -> Option<&str> {
        self.last_persist_error.as_deref()
    }

    /// The conversation history, for the UI to render and count.
    /// The session owns it: it is loaded from the state file by
    /// [`ChatSession::restore_state`] and saved after every turn.
    pub fn conversation(&self) -> &Conversation {
        &self.assistant.conversation
    }

    /// The attached Twin Memory store, if a Twin is attached.
    pub fn memory_store(&self) -> Option<&TwinMemoryStore> {
        self.twin.as_ref().map(|(_, store)| store)
    }

    /// Replace the attached Twin Memory store between turns. The
    /// node UI owns the shared store: it hands the session a
    /// fresh copy before each turn — so entries written directly
    /// (the Memory page) are visible to chat — and takes the
    /// session's copy back afterwards, so the turn's signed
    /// summary lands in the shared store. No-op without a Twin.
    pub fn replace_memory_store(&mut self, store: TwinMemoryStore) {
        if let Some((_, slot)) = self.twin.as_mut() {
            *slot = store;
        }
    }

    /// Load conversation + memory from the state file, if one
    /// is set and the file exists. A missing file means a fresh
    /// session, not an error. A damaged file is an error —
    /// silently treating it as empty would lose memories.
    pub fn restore_state(&mut self) -> Result<(), PersistError> {
        let Some(path) = self.state_path.clone() else {
            return Ok(());
        };
        if !path.exists() {
            return Ok(());
        }
        self.assistant = load_assistant(&path)?;
        Ok(())
    }

    /// Save conversation + memory to the state file, if one is
    /// set. No-op without a path.
    pub fn save_state(&self) -> Result<(), PersistError> {
        let Some(path) = &self.state_path else {
            return Ok(());
        };
        save_assistant(&self.assistant, path)
    }

    fn save_best_effort(&mut self) {
        match self.save_state() {
            Ok(()) => self.last_persist_error = None,
            Err(e) => self.last_persist_error = Some(e.to_string()),
        }
    }

    fn due_now(&self) -> Vec<String> {
        let Some((_, store)) = self.twin.as_ref() else {
            return Vec::new();
        };
        match list_due_reminders(store, &self.gate, now_secs()) {
            Ok(due) => due.into_iter().map(|r| r.text).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Record a finished turn as a signed Twin Memory entry,
    /// when a Twin is attached. A failure here never fails the
    /// turn — the answer already stands.
    fn record_summary(
        &mut self,
        task_id: &str,
        user_message: &str,
        answer: &str,
    ) -> Option<MergeReport> {
        let (identity, store) = self.twin.as_mut()?;
        let mut summariser = TurnSummariser::new(
            identity,
            store,
            self.device_id.clone(),
            true,
            TrustLevel::Paired,
        );
        summariser
            .record(task_id, user_message, answer)
            .ok()
            .flatten()
    }

    /// Run one turn: tool call or model chat. See the module
    /// docs for the order. Tools run with no model; chat
    /// without a model is refused with the fix.
    pub fn chat(&mut self, request: ChatRequest) -> Result<ChatReply, ChatError> {
        // 1. Tools first — they work with no model installed.
        if let Some(intent) = parse_tool_intent(&request.message) {
            return self.chat_tool(request, intent);
        }

        // 2. Chat needs a model. Refuse plainly, with the fix.
        let Some(backend) = self.backend.as_deref() else {
            let message = match &self.backend_choice {
                BackendChoice::NoModel { message } => message.clone(),
                _ => self.persona.no_model_message(&self.config.model_dir()),
            };
            return Err(ChatError::NoModel(message));
        };

        // 3. Recall past summaries from Twin Memory into context.
        let mut past_summaries_used = Vec::new();
        let mut extra = self.persona.system_prompt();
        if let Some((_, store)) = self.twin.as_ref() {
            let past = load_past_summaries(store, &request.message, 3);
            if !past.is_empty() {
                // The summary sentence plus its facts: the facts
                // are where the remembered detail lives ("blue"),
                // the summary alone is often generic.
                past_summaries_used = past
                    .iter()
                    .map(|s| {
                        if s.facts.is_empty() {
                            s.summary.clone()
                        } else {
                            format!("{} ({})", s.summary, s.facts.join("; "))
                        }
                    })
                    .collect();
                let block = past_context_block(&past);
                extra.push_str("\n\n");
                extra.push_str(&block);
            }
        }

        // 4. The turn itself: routed by the Twin first, persona
        //    + past summaries in the prompt.
        let turn: AssistantTurn = self.assistant.turn_with_context(
            &request.message,
            &request.task_id,
            request.sensitivity,
            &self.devices,
            backend,
            &extra,
        )?;

        // 5. Summarise the turn into signed Twin Memory.
        let summary_report = self.record_summary(&request.task_id, &request.message, &turn.answer);

        // 6. Surface due reminders, and save state.
        let due_reminders = self.due_now();
        let mut answer = turn.answer.clone();
        if !due_reminders.is_empty() {
            answer.push_str("\n\nWhile you're here — you have reminders due:\n");
            for r in &due_reminders {
                answer.push_str(&format!("- {r}\n"));
            }
            answer = answer.trim_end().to_string();
        }
        self.save_best_effort();

        Ok(ChatReply {
            answer,
            device: Some(turn.device),
            memories_used: turn.memories_used,
            past_summaries_used,
            tools_used: Vec::new(),
            summary_report,
            due_reminders,
        })
    }

    /// Run a tool turn. The exchange is recorded in the
    /// conversation and, when a Twin is attached, summarised
    /// into Twin Memory — the assistant remembers it did the
    /// thing, not just that it was asked.
    fn chat_tool(
        &mut self,
        request: ChatRequest,
        intent: ToolIntent,
    ) -> Result<ChatReply, ChatError> {
        self.assistant.conversation.add_user(&request.message);
        let (answer, tools_used, memories_used) = match intent {
            ToolIntent::CreateReminder { text, due_in_secs } => {
                let Some((identity, store)) = self.twin.as_mut() else {
                    return Err(ChatError::Tool(ToolError::CantDo(
                        "set reminders — there's no Twin memory attached to keep them in."
                            .to_string(),
                    )));
                };
                let due = now_secs() + due_in_secs;
                let (reminder, _) = create_reminder(
                    identity,
                    store,
                    &self.device_id.clone(),
                    &self.gate.clone(),
                    &text,
                    due,
                )?;
                let when = if due_in_secs >= 3600 {
                    format!("{} hour(s)", due_in_secs / 3600)
                } else {
                    format!("{} minute(s)", due_in_secs / 60)
                };
                (
                    format!(
                        "Done — I'll remind you to \"{}\" in {}. \
                         I'll show it here when it's due. I don't send notifications \
                         in this build, so check in with me.",
                        reminder.text, when
                    ),
                    vec!["reminder".to_string()],
                    Vec::new(),
                )
            }
            ToolIntent::UnparseableReminder { text } => (
                format!(
                    "I can set that reminder, but I can't work out when — \
                     I only understand minutes and hours, like \"remind me to {text} \
                     in 30 minutes\".",
                    text = text
                ),
                vec!["reminder".to_string()],
                Vec::new(),
            ),
            ToolIntent::ListDueReminders => {
                let due = self.due_now();
                let answer = if due.is_empty() {
                    "Nothing due right now.".to_string()
                } else {
                    let mut out = String::from("These are due:\n");
                    for r in &due {
                        out.push_str(&format!("- {r}\n"));
                    }
                    out.trim_end().to_string()
                };
                (answer, vec!["reminder".to_string()], Vec::new())
            }
            ToolIntent::ListReminders => {
                let pending: Vec<crate::tools::Reminder> = match self.twin.as_ref() {
                    Some((_, store)) => crate::tools::list_reminders(store, &self.gate)
                        .into_iter()
                        .filter(|r| !r.done)
                        .collect(),
                    None => Vec::new(),
                };
                let answer = if pending.is_empty() {
                    "No reminders set. Say \"remind me to … in 30 minutes\" and I'll keep it here."
                        .to_string()
                } else {
                    let now = now_secs();
                    let mut out = format!(
                        "You have {} pending reminder{}:\n",
                        pending.len(),
                        if pending.len() == 1 { "" } else { "s" }
                    );
                    for r in &pending {
                        let when = if r.due_secs <= now {
                            "due now".to_string()
                        } else if r.due_secs - now < 3600 {
                            format!("in {} minute(s)", (r.due_secs - now) / 60)
                        } else {
                            format!("in {} hour(s)", (r.due_secs - now) / 3600)
                        };
                        out.push_str(&format!("- {} ({})\n", r.text, when));
                    }
                    out.trim_end().to_string()
                };
                (answer, vec!["reminder".to_string()], Vec::new())
            }
            ToolIntent::ListMemories => {
                let Some((_, store)) = self.twin.as_ref() else {
                    return Err(ChatError::Tool(ToolError::CantDo(
                        "list your memories — there's no Twin memory attached.".to_string(),
                    )));
                };
                let direct: Vec<(&str, &str)> = store
                    .entries()
                    .values()
                    .filter(|e| {
                        !e.key.starts_with("turn.summary.") && !e.key.starts_with("reminder.")
                    })
                    .map(|e| (e.key.as_str(), e.value.as_str()))
                    .collect();
                let summaries = store
                    .entries()
                    .keys()
                    .filter(|k| k.starts_with("turn.summary."))
                    .count();
                let reminders = crate::tools::list_reminders(store, &self.gate)
                    .iter()
                    .filter(|r| !r.done)
                    .count();
                let mut notes: Vec<String> = Vec::new();
                if summaries > 0 {
                    notes.push(format!(
                        "{summaries} conversation summar{} from our chats",
                        if summaries == 1 { "y" } else { "ies" }
                    ));
                }
                if reminders > 0 {
                    notes.push(format!(
                        "{reminders} pending reminder{}",
                        if reminders == 1 { "" } else { "s" }
                    ));
                }
                let answer = if direct.is_empty() && summaries == 0 {
                    "Twin Memory is empty right now — I haven't stored anything about you yet. Tell me something to remember, or add it on the Memory page.".to_string()
                } else if direct.is_empty() {
                    format!(
                        "No direct memories stored yet — but Twin Memory holds {}. Tell me something to remember, or add it on the Memory page.",
                        notes.join(" and ")
                    )
                } else {
                    let mut out =
                        format!("Here's what Twin Memory holds ({} entries): ", direct.len());
                    out.push_str(
                        &direct
                            .iter()
                            .map(|(k, v)| format!("{k}: {v}"))
                            .collect::<Vec<_>>()
                            .join("; "),
                    );
                    if !notes.is_empty() {
                        out.push_str(&format!(" (plus {}).", notes.join(" and ")));
                    }
                    out
                };
                let used = direct.iter().map(|(k, _)| k.to_string()).collect();
                (answer, vec!["memory_search".to_string()], used)
            }
            ToolIntent::SearchMemory { query } => {
                let Some((_, store)) = self.twin.as_ref() else {
                    return Err(ChatError::Tool(ToolError::CantDo(
                        "search your memory — there's no Twin memory attached.".to_string(),
                    )));
                };
                let hits = search_twin_memory(store, &self.gate, &query, 3)?;
                if hits.is_empty() {
                    (
                        self.persona.nothing_found(&query),
                        vec!["memory_search".to_string()],
                        Vec::new(),
                    )
                } else {
                    let mut out = format!("Here's what I found about \"{query}\":\n");
                    let mut used = Vec::new();
                    for hit in &hits {
                        out.push_str(&format!("- {}\n", hit.snippet));
                        used.push(hit.key.clone());
                    }
                    (
                        out.trim_end().to_string(),
                        vec!["memory_search".to_string()],
                        used,
                    )
                }
            }
            ToolIntent::RouteWork {
                description,
                sensitivity,
                workload,
            } => {
                let decision = route_work(&self.devices, &description, sensitivity, workload)?;
                (
                    decision.reason.clone(),
                    vec!["route_work".to_string()],
                    Vec::new(),
                )
            }
        };
        self.assistant.conversation.add_assistant(&answer);
        let summary_report = self.record_summary(&request.task_id, &request.message, &answer);
        let due_reminders = self.due_now();
        self.save_best_effort();
        Ok(ChatReply {
            answer,
            device: None,
            memories_used,
            past_summaries_used: Vec::new(),
            tools_used,
            summary_report,
            due_reminders,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::device::Capability;

    fn dev(name: &str, cores: u32, trust: TrustLevel) -> KnownDevice {
        KnownDevice {
            id: DeviceId(name.into()),
            trust,
            capability: Capability {
                device_name: name.into(),
                cpu_cores: cores,
                ram_gb: 16.0,
                has_npu: false,
                battery_percent: None,
                plugged_in: true,
            },
        }
    }

    fn paired_devices() -> Vec<KnownDevice> {
        vec![
            dev("stranger", 64, TrustLevel::Untrusted),
            dev("my-laptop", 8, TrustLevel::Paired),
            dev("desktop", 16, TrustLevel::PairedWithEnclave),
        ]
    }

    fn local_config() -> AiConfig {
        AiConfig {
            backend: Some(crate::config::BackendKind::Local),
            ..AiConfig::default()
        }
    }

    fn session() -> ChatSession {
        ChatSession::new(local_config(), paired_devices(), DeviceId("desktop".into())).unwrap()
    }

    fn session_with_twin() -> ChatSession {
        let twin = TwinIdentity::generate();
        let store = TwinMemoryStore::new(&twin);
        session().with_twin(twin, store)
    }

    #[test]
    fn intent_parser_reminders() {
        assert_eq!(
            parse_tool_intent("Remind me to water the plants in 30 minutes"),
            Some(ToolIntent::CreateReminder {
                text: "water the plants".to_string(),
                due_in_secs: 1800,
            })
        );
        assert_eq!(
            parse_tool_intent("remind me to call Alex in 2 hours"),
            Some(ToolIntent::CreateReminder {
                text: "call Alex".to_string(),
                due_in_secs: 7200,
            })
        );
        assert!(matches!(
            parse_tool_intent("remind me to call Alex tomorrow"),
            Some(ToolIntent::UnparseableReminder { .. })
        ));
        assert_eq!(
            parse_tool_intent("what reminders are due?"),
            Some(ToolIntent::ListDueReminders)
        );
        // Ordinary chat is not a tool call.
        assert_eq!(parse_tool_intent("Hello, how are you?"), None);
        assert_eq!(
            parse_tool_intent("Remind me of the capital of France"),
            None
        );
    }

    #[test]
    fn intent_parser_memory_search_and_routing() {
        assert_eq!(
            parse_tool_intent("What did I say about my favourite colour?"),
            Some(ToolIntent::SearchMemory {
                query: "my favourite colour".to_string(),
            })
        );
        assert_eq!(
            parse_tool_intent("search my memory for gardening"),
            Some(ToolIntent::SearchMemory {
                query: "gardening".to_string(),
            })
        );
        assert!(matches!(
            parse_tool_intent("Which device should run this model summary?"),
            Some(ToolIntent::RouteWork {
                workload: WorkloadKind::Model,
                ..
            })
        ));
        assert!(matches!(
            parse_tool_intent("run the backup"),
            Some(ToolIntent::RouteWork {
                workload: WorkloadKind::Background,
                sensitivity: Sensitivity::Private,
                ..
            })
        ));
    }

    #[test]
    fn no_model_session_refuses_chat_with_the_fix() {
        let dir = std::env::temp_dir().join(format!("acm-ai-chat-nomodel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = AiConfig {
            model_dir: Some(dir),
            ..AiConfig::default()
        };
        let mut s = ChatSession::new(config, paired_devices(), DeviceId("desktop".into())).unwrap();
        assert!(!s.has_model());
        assert!(matches!(s.backend_choice(), BackendChoice::NoModel { .. }));
        assert!(s.greeting().contains("bash scripts/download-model.sh"));
        let err = s.chat(ChatRequest::private("Hello", "t1")).unwrap_err();
        match err {
            ChatError::NoModel(msg) => {
                assert!(msg.contains("haven't got a model installed"));
                assert!(msg.contains("bash scripts/download-model.sh"));
            }
            other => panic!("expected NoModel, got {other:?}"),
        }
    }

    #[test]
    fn no_model_session_still_runs_tools() {
        let dir = std::env::temp_dir().join(format!("acm-ai-chat-nomodel2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = AiConfig {
            model_dir: Some(dir),
            ..AiConfig::default()
        };
        let twin = TwinIdentity::generate();
        let store = TwinMemoryStore::new(&twin);
        let mut s = ChatSession::new(config, paired_devices(), DeviceId("desktop".into()))
            .unwrap()
            .with_twin(twin, store);
        // Routing needs no model.
        let reply = s
            .chat(ChatRequest::private(
                "Which device should run this model summary?",
                "t1",
            ))
            .unwrap();
        assert_eq!(reply.tools_used, vec!["route_work".to_string()]);
        assert!(reply.answer.contains("desktop"));
        assert!(reply.device.is_none());
    }

    #[test]
    fn reminder_tool_round_trip_through_chat() {
        let mut s = session_with_twin();
        let reply = s
            .chat(ChatRequest::private(
                "Remind me to water the plants in 30 minutes",
                "t1",
            ))
            .unwrap();
        assert_eq!(reply.tools_used, vec!["reminder".to_string()]);
        assert!(reply.answer.contains("water the plants"));
        assert!(reply.answer.contains("don't send notifications"));
        // The reminder is in the store, and the turn was recorded.
        let (_, store) = s.twin.as_ref().unwrap();
        assert_eq!(crate::tools::list_reminders(store, &s.gate).len(), 1);
        assert!(reply.summary_report.is_some());
        // Asking what's due (not yet due) says nothing is due.
        let reply = s
            .chat(ChatRequest::private("What reminders are due?", "t2"))
            .unwrap();
        assert!(reply.answer.contains("Nothing due"));
    }

    #[test]
    fn reminder_tool_without_twin_says_so_honestly() {
        let mut s = session();
        let err = s
            .chat(ChatRequest::private(
                "Remind me to water the plants in 30 minutes",
                "t1",
            ))
            .unwrap_err();
        assert!(matches!(err, ChatError::Tool(ToolError::CantDo(_))));
    }

    #[test]
    fn unparseable_reminder_is_an_honest_reply_not_an_error() {
        let mut s = session_with_twin();
        let reply = s
            .chat(ChatRequest::private(
                "Remind me to call Alex tomorrow",
                "t1",
            ))
            .unwrap();
        assert!(reply.answer.contains("can't work out when"));
        assert!(reply.answer.contains("30 minutes"));
    }

    #[test]
    fn model_turn_recalls_past_summaries_from_twin_memory() {
        let path =
            std::env::temp_dir().join(format!("acm-ai-chat-recall-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut s = session_with_twin().with_state_path(path.clone());
        // First session, first turn: favourite colour is blue.
        s.chat(ChatRequest::private(
            "My favourite colour is blue.",
            "turn-1",
        ))
        .unwrap();
        // Simulate a restart: new session, same Twin store and
        // same state file.
        let (identity, store) = s.twin.take().unwrap();
        let mut s2 = session()
            .with_twin(identity, store)
            .with_state_path(path.clone());
        s2.restore_state().unwrap();
        let reply = s2
            .chat(ChatRequest::private(
                "What is my favourite colour?",
                "turn-2",
            ))
            .unwrap();
        // The past summary was loaded into context from Twin Memory.
        assert_eq!(reply.past_summaries_used.len(), 1);
        assert!(reply.past_summaries_used[0].contains("blue"));
        // And the local memory, restored from the state file,
        // answers the question too.
        assert!(reply
            .memories_used
            .iter()
            .any(|m| m.contains("favourite colour")));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn intent_parser_absolute_reminder_times() {
        // 2023-11-14 22:13:20 UTC; 23:30 is still ahead today.
        let now = 1_700_000_000;
        assert_eq!(
            parse_tool_intent_at("Remind me to call back at 23:30", now),
            Some(ToolIntent::CreateReminder {
                text: "call back".to_string(),
                due_in_secs: 23 * 3600 + 30 * 60 - (now % 86_400),
            })
        );
        // 21:00 has passed, so it rolls to tomorrow.
        assert_eq!(
            parse_tool_intent_at("remind me to call back at 21:00", now),
            Some(ToolIntent::CreateReminder {
                text: "call back".to_string(),
                due_in_secs: 86_400 + 21 * 3600 - (now % 86_400),
            })
        );
        // Garbage times are not reminders with a time.
        assert!(matches!(
            parse_tool_intent_at("remind me to call back at 25:00", now),
            Some(ToolIntent::UnparseableReminder { .. })
        ));
        assert!(matches!(
            parse_tool_intent_at("remind me to call back at 18:00 tomorrow", now),
            Some(ToolIntent::UnparseableReminder { .. })
        ));
    }

    #[test]
    fn intent_parser_reminder_with_lead_in() {
        // The reminder intent may follow a greeting or lead-in;
        // it must still fire, with the original casing kept.
        assert_eq!(
            parse_tool_intent_at(
                "Quick one: remind me to File the Report in 5 minutes",
                1_700_000_000
            ),
            Some(ToolIntent::CreateReminder {
                text: "File the Report".to_string(),
                due_in_secs: 5 * 60,
            })
        );
        // Still anchored behaviour for the plain form.
        assert_eq!(
            parse_tool_intent_at("Remind me to stretch in 2 minutes", 1_700_000_000),
            Some(ToolIntent::CreateReminder {
                text: "stretch".to_string(),
                due_in_secs: 2 * 60,
            })
        );
    }

    #[test]
    fn intent_parser_bare_memory_question_lists_memories() {
        assert_eq!(
            parse_tool_intent("What do you remember about me?"),
            Some(ToolIntent::ListMemories)
        );
        assert_eq!(
            parse_tool_intent("What did I tell you?"),
            Some(ToolIntent::ListMemories)
        );
        // A topic is still a search, not a list.
        assert_eq!(
            parse_tool_intent("What did I say about my favourite colour?"),
            Some(ToolIntent::SearchMemory {
                query: "my favourite colour".to_string(),
            })
        );
    }

    #[test]
    fn intent_parser_reminder_listing_is_not_due_only() {
        assert_eq!(
            parse_tool_intent("What reminders do I have?"),
            Some(ToolIntent::ListReminders)
        );
        assert_eq!(
            parse_tool_intent("list my reminders"),
            Some(ToolIntent::ListReminders)
        );
        assert_eq!(
            parse_tool_intent("What reminders are due?"),
            Some(ToolIntent::ListDueReminders)
        );
        assert_eq!(
            parse_tool_intent("any reminders due?"),
            Some(ToolIntent::ListDueReminders)
        );
    }

    #[test]
    fn list_memories_tool_answers_from_twin_memory() {
        let mut s = session_with_twin();
        // Seed a direct memory entry through the session's store.
        {
            let (identity, store) = s.twin.as_mut().unwrap();
            store
                .set(
                    identity,
                    "pref.tone",
                    "warm",
                    false,
                    &DeviceId("desktop".into()),
                )
                .unwrap();
        }
        let reply = s
            .chat(ChatRequest::private("What do you remember about me?", "t1"))
            .unwrap();
        assert_eq!(reply.tools_used, vec!["memory_search".to_string()]);
        assert!(reply.answer.contains("pref.tone: warm"));
        assert_eq!(reply.memories_used, vec!["pref.tone".to_string()]);
    }

    #[test]
    fn list_memories_tool_is_honest_when_empty() {
        let mut s = session_with_twin();
        let reply = s
            .chat(ChatRequest::private("What do you remember about me?", "t1"))
            .unwrap();
        assert!(reply.answer.contains("Twin Memory is empty"));
    }

    #[test]
    fn list_reminders_tool_lists_pending_not_just_due() {
        let mut s = session_with_twin();
        s.chat(ChatRequest::private(
            "Remind me to water the plants in 30 minutes",
            "t1",
        ))
        .unwrap();
        let reply = s
            .chat(ChatRequest::private("What reminders do I have?", "t2"))
            .unwrap();
        assert_eq!(reply.tools_used, vec!["reminder".to_string()]);
        assert!(reply.answer.contains("water the plants"));
        assert!(reply.answer.contains("30 minute"));
    }

    #[test]
    fn session_accessors_expose_conversation_and_store() {
        let mut s = session_with_twin();
        assert_eq!(s.conversation().len(), 0);
        assert!(s.memory_store().is_some());
        s.chat(ChatRequest::private("Hello there.", "t1")).unwrap();
        assert_eq!(s.conversation().len(), 2);
        // A store handed in between turns replaces the session's copy.
        let replacement = {
            let (identity, _) = s.twin.as_ref().unwrap();
            TwinMemoryStore::new(identity)
        };
        s.replace_memory_store(replacement);
        assert_eq!(s.memory_store().unwrap().len(), 0);
        // And a session without a Twin has no store to replace.
        let mut bare = session();
        assert!(bare.memory_store().is_none());
        bare.replace_memory_store(TwinMemoryStore::new(&TwinIdentity::generate()));
        assert!(bare.memory_store().is_none());
    }

    #[test]
    fn model_turn_carries_persona_and_history() {
        let mut s = session();
        let reply = s.chat(ChatRequest::private("Hello there.", "t1")).unwrap();
        assert_eq!(reply.device.as_ref().unwrap().0, "desktop");
        assert!(reply.tools_used.is_empty());
        assert_eq!(s.assistant.conversation.len(), 2);
    }

    #[test]
    fn private_turn_with_only_untrusted_devices_is_an_error() {
        let mut s = ChatSession::new(
            local_config(),
            vec![dev("stranger", 64, TrustLevel::Untrusted)],
            DeviceId("stranger".into()),
        )
        .unwrap();
        let err = s.chat(ChatRequest::private("Hello", "t1")).unwrap_err();
        assert!(matches!(err, ChatError::Routing(_)));
    }

    #[test]
    fn state_file_round_trip_across_sessions() {
        let path =
            std::env::temp_dir().join(format!("acm-ai-chat-state-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut s = session().with_state_path(path.clone());
        s.chat(ChatRequest::private("My favourite colour is blue.", "t1"))
            .unwrap();
        assert!(path.exists());
        assert!(s.last_persist_error().is_none());
        // A new session restores the conversation.
        let mut s2 = session().with_state_path(path.clone());
        s2.restore_state().unwrap();
        assert_eq!(s2.assistant.conversation.len(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn restore_state_missing_file_is_a_fresh_session() {
        let path = std::env::temp_dir().join(format!(
            "acm-ai-chat-state-missing-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut s = session().with_state_path(path);
        assert!(s.restore_state().is_ok());
        assert!(s.assistant.conversation.is_empty());
    }

    #[test]
    fn due_reminders_are_surfacing_in_model_replies() {
        let mut s = session_with_twin();
        // A reminder already due: create it directly, due in the past.
        {
            let (identity, store) = s.twin.as_mut().unwrap();
            let gate = s.gate.clone();
            let device = s.device_id.clone();
            crate::tools::create_reminder(
                identity,
                store,
                &device,
                &gate,
                "Water the plants",
                now_secs() - 5,
            )
            .unwrap();
        }
        let reply = s.chat(ChatRequest::private("Hello there.", "t1")).unwrap();
        assert_eq!(reply.due_reminders, vec!["Water the plants".to_string()]);
        assert!(reply.answer.contains("Water the plants"));
    }
}
