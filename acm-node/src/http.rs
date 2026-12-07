//! `node ui` — the ACM Twin app: a local web UI served by the node itself.
//!
//! One complete product, not a developer tool: setup → Twin → devices →
//! assistant → memory → tasks, in one navigation. The UI is plain HTML /
//! CSS / vanilla JS (in `acm-node/ui/`, embedded at compile time with
//! `include_str!`), served over HTTP on localhost by default. No new
//! toolchain, no JavaScript framework, no CDN, no cloud: every number,
//! list and status the UI shows comes from the real Twin store and node
//! state on this machine, through the JSON API below.
//!
//! Transport: `tokio::net::TcpListener` (tokio is already a workspace
//! dependency; no new crate). The peer listener that accepts iroh
//! connections runs alongside it, so pairing and task routing work from
//! the UI: when a peer dials in, the pairing code for that connection is
//! stored in shared state and the UI shows it live.
//!
//! Binding: localhost (`127.0.0.1`) by default. Bind another interface
//! only with `ACM_UI_HOST` (e.g. `0.0.0.0` to open it from a phone on
//! the same home network) — the UI says so on the setup page, and the
//! trust implication is stated there: same-network only, paired
//! devices only, no account, no password, anyone on your network who
//! can reach the port can use the UI.
//!
//! Honest limits, shown in the UI rather than papered over:
//! - A paired device's capability is shown only once the peer has
//!   advertised it in a signed manifest; until then the UI says so.
//! - Chat runs through the complete assistant session
//!   (`acm_ai::ChatSession`): persona, conversation history, Twin
//!   Memory recall and the three tools (reminders, memory search,
//!   device routing). It needs a model: by default mistral.rs with
//!   Qwen3-0.6B, installed once with `bash scripts/download-model.sh`.
//!   With no model installed, chat is refused with the fix —
//!   never answered as if a model were there — while the tools
//!   still work. The UI names the backend that answered (or that
//!   refused) on every reply.
//! - Reminders are kept in signed Twin Memory (chat-created) and in
//!   `reminders.json` next to the Twin key file (created on the
//!   Reminders page); the Reminders page lists both. They are real,
//!   persisted reminders — but nothing wakes the machine to fire
//!   them; the UI lists what is due.
//! - The MCP toggle starts/stops the real `node mcp-serve` process and
//!   shows its recent output. The MCP server itself speaks JSON-RPC on
//!   stdio, as before.

use std::collections::VecDeque;
use std::fs;
use std::io::BufRead as _;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use acm_ai::{
    complete_reminder, list_reminders, run_ai_task, AiConfig, AiKind, AiTask, BackendChoice,
    BackendKind, ChatError, ChatRequest, ChatSession, LocalBackend, ToolGate,
};
use acm_core::{fresh_nonce, Capability, DeviceId, Sensitivity, SignedHandshake, Task, TrustLevel};
use acm_net::{EndpointId, FramedChannel, IrohTransport, PairingSession};
use acm_twin::keychain::{detect_backend, keychain_available, StorageBackend};
use acm_twin::revocation::RevocationList;
use acm_twin::{sign_agent_card, TwinIdentity, TwinMemoryStore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{
    authenticate, first_ip_addr, key_path, known_devices, lan_ip, load_or_create_memory,
    load_or_create_twin, load_paired_ids, memory_path, note_paired, paired_path,
    twin_manifest_for_card,
};

/// The assistant's display name. Matches the profile name the A2A
/// Agent Card is built from (`twin_manifest_for_card` in `node.rs`),
/// so the chat, the card and the Twin all name the same assistant.
pub const ASSISTANT_NAME: &str = "Guy";

/// Default UI port. Override with `ACM_UI_PORT`.
const DEFAULT_PORT: u16 = 8080;

/// How long a pairing code shown by the listener stays valid in the
/// UI before it is cleared as stale (the underlying `PairingCode`
/// also expires on its own).
const PENDING_CODE_TTL_SECS: u64 = 600;

/// Cap on a chat message / task / memory value the UI will accept.
const MAX_BODY_BYTES: usize = 1_000_000;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// This device's capability, measured here rather than hard-coded:
/// CPU cores from the OS, total RAM from `/proc/meminfo` on Linux.
/// `ram_gb` is `None` where the OS does not report it (non-Linux);
/// the UI renders that as "not reported", never as a made-up number.
fn local_capability() -> (Capability, Option<f64>) {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let ram_gb = read_total_ram_gb();
    (
        Capability {
            device_name: "this-node".into(),
            cpu_cores: cores,
            ram_gb: ram_gb.unwrap_or(0.0),
            has_npu: false,
            battery_percent: None,
            plugged_in: true,
        },
        ram_gb,
    )
}

#[cfg(target_os = "linux")]
fn read_total_ram_gb() -> Option<f64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: f64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1_048_576.0);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn read_total_ram_gb() -> Option<f64> {
    None
}

// ── Reminders (UI-owned, persisted) ────────────────────────────────

/// One reminder, kept by this UI in `reminders.json` next to the Twin
/// key file. Real persisted state: created here, listed here, marked
/// done here. Nothing in this prototype wakes the machine to fire a
/// reminder — the UI lists what is due, and says so.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reminder {
    pub id: String,
    pub text: String,
    pub due_unix: u64,
    pub created_unix: u64,
    pub done: bool,
}

fn reminder_is_due(r: &Reminder, now: u64) -> bool {
    !r.done && r.due_unix <= now
}

// ── Shared state ───────────────────────────────────────────────────

/// The pairing code for a connection in progress, so the UI can show
/// it live while the peer types it on its side.
#[derive(Debug, Clone)]
struct PendingCode {
    code: String,
    since_unix: u64,
    peer: String,
}

/// A running `node mcp-serve` child process, with its recent stdout
/// lines for the UI to show.
struct McpProc {
    child: Child,
    log: Arc<Mutex<VecDeque<String>>>,
}

pub struct State {
    twin: Arc<TwinIdentity>,
    memory: TwinMemoryStore,
    /// The complete assistant session: persona, conversation
    /// history, resolved backend, Twin identity and a working
    /// copy of Twin Memory. Built once at startup; the shared
    /// `memory` above stays the source of truth for the other
    /// endpoints, and each chat turn hands the session a fresh
    /// copy of it and takes the session's copy back afterwards
    /// (see `do_chat`).
    session: ChatSession,
    reminders: Vec<Reminder>,
    pending_code: Option<PendingCode>,
    mcp: Option<McpProc>,
    iroh_addr: Option<SocketAddr>,
    lan: Option<IpAddr>,
    started_at: u64,
    chat_seq: u64,
}

#[derive(Clone)]
pub struct App {
    inner: Arc<Mutex<State>>,
}

impl App {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn twin(&self) -> Arc<TwinIdentity> {
        self.lock().twin.clone()
    }

    fn twin_id(&self) -> String {
        self.twin().twin_id().0.clone()
    }

    fn reminders_path(&self) -> PathBuf {
        let mut p = key_path();
        p.set_file_name("reminders.json");
        p
    }

    /// Load the Twin, its memory store, the saved conversation and
    /// the saved reminders from the files next to the Twin key.
    /// Creates the Twin key on first run, exactly like the other
    /// subcommands. Builds the assistant session once, with the
    /// Twin attached and the conversation restored from its state
    /// file — a damaged state file is an error, like a damaged
    /// memory file, never silently treated as empty.
    fn load() -> Result<State, String> {
        let twin = Arc::new(load_or_create_twin(&key_path())?);
        let memory = load_or_create_memory(&twin)?;
        let assistant_path = {
            let mut p = key_path();
            p.set_file_name("assistant.json");
            p
        };
        // The session needs its own Twin identity (it owns the
        // one it signs with) while shared state keeps the Arc:
        // rebuild it from the same key bytes.
        let session_identity = TwinIdentity::from_private_keys(
            &twin.signing_private_key_bytes(),
            &twin.recovery_private_key_bytes(),
        )
        .map_err(|e| format!("cannot rebuild the Twin identity for the assistant: {e}"))?;
        let twin_id = twin.twin_id().0.clone();
        let config = ai_config_from_env();
        // The device list is fixed at startup: known_devices()
        // derives it from the Twin id alone (this device + the
        // untrusted stranger), so it cannot go stale when a peer
        // pairs later. If it ever reads paired.json, the session
        // needs a way to refresh its devices per turn.
        let mut session = ChatSession::new(config, known_devices(&twin_id), DeviceId(twin_id))
            .map_err(|e| format!("cannot start the assistant session: {e}"))?
            .with_twin(session_identity, memory.clone())
            .with_state_path(assistant_path.clone());
        session.restore_state().map_err(|e| {
            format!(
                "cannot load {}: {e} (the file is kept, not overwritten)",
                assistant_path.display()
            )
        })?;
        let reminders_path = {
            let mut p = key_path();
            p.set_file_name("reminders.json");
            p
        };
        let reminders = if reminders_path.exists() {
            let text = fs::read_to_string(&reminders_path)
                .map_err(|e| format!("cannot read {}: {e}", reminders_path.display()))?;
            serde_json::from_str::<Vec<Reminder>>(&text).map_err(|e| {
                format!(
                    "cannot parse {}: {e} (the file is kept, not overwritten)",
                    reminders_path.display()
                )
            })?
        } else {
            Vec::new()
        };
        Ok(State {
            twin,
            memory,
            session,
            reminders,
            pending_code: None,
            mcp: None,
            iroh_addr: None,
            lan: lan_ip(),
            started_at: now_secs(),
            chat_seq: 1,
        })
    }

    fn save_memory(&self) -> Result<(), String> {
        let st = self.lock();
        st.memory
            .save(&memory_path())
            .map_err(|e| format!("could not save Twin Memory: {e}"))
    }

    fn save_reminders(&self) -> Result<(), String> {
        let st = self.lock();
        let text = serde_json::to_string_pretty(&st.reminders)
            .map_err(|e| format!("could not serialise reminders: {e}"))?;
        fs::write(self.reminders_path(), text).map_err(|e| format!("could not save reminders: {e}"))
    }
}

// ── Minimal HTTP plumbing (tokio, no new crate) ────────────────────

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Response {
    fn text(status: u16, content_type: &'static str, body: String) -> Self {
        Self {
            status,
            content_type,
            body: body.into_bytes(),
        }
    }

    fn json(status: u16, value: Value) -> Self {
        Self::text(status, "application/json", value.to_string())
    }

    fn ok_json(value: Value) -> Self {
        Self::json(200, value)
    }

    fn err(status: u16, message: &str) -> Self {
        Self::json(status, json!({"ok": false, "error": message}))
    }

    fn reason(&self) -> &'static str {
        match self.status {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            400 => "Bad Request",
            404 => "Not Found",
            405 => "Method Not Allowed",
            500 => "Internal Server Error",
            _ => "OK",
        }
    }
}

struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
}

/// Read one HTTP request: headers up to the blank line, then exactly
/// `Content-Length` body bytes. Bodies over 1 MB are refused.
async fn read_request(stream: &mut TcpStream) -> Result<Option<Request>, String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if buf.len() > 65_536 {
            return Err("request headers too large".into());
        }
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = find_subslice(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let mut lines = head.lines();
            let first = lines.next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let raw_path = parts.next().unwrap_or("/").to_string();
            let path = raw_path.split('?').next().unwrap_or("/").to_string();
            let mut content_length = 0usize;
            for line in lines {
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
            }
            if content_length > MAX_BODY_BYTES {
                return Err("request body too large".into());
            }
            let mut body = buf[end + 4..].to_vec();
            while body.len() < content_length {
                let n = stream
                    .read(&mut chunk)
                    .await
                    .map_err(|e| format!("read failed: {e}"))?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            body.truncate(content_length);
            return Ok(Some(Request { method, path, body }));
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn write_response(stream: &mut TcpStream, resp: &Response) -> Result<(), String> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        resp.reason(),
        resp.content_type,
        resp.body.len()
    );
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    stream
        .write_all(&resp.body)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn json_body(req: &Request) -> Result<Value, Response> {
    serde_json::from_slice::<Value>(&req.body)
        .map_err(|e| Response::err(400, &format!("request body is not valid JSON: {e}")))
}

fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str, Response> {
    v.get(name)
        .and_then(|x| x.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Response::err(400, &format!("missing or empty field: {name}")))
}

// ── API: status, devices, memory ───────────────────────────────────

/// Is a local Ollama reachable on its default port? A plain TCP
/// probe — no prompt is sent. Used only to label the chat backend
/// honestly in the UI.
async fn ollama_reachable() -> bool {
    tokio::time::timeout(
        Duration::from_millis(300),
        TcpStream::connect("127.0.0.1:11434"),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}

/// The assistant configuration for this node: the config file
/// plus environment, as `acm-ai` defines it — with the UI's own
/// older knob (`ACM_UI_BACKEND=ollama|local`) mapped onto it,
/// unless `ACM_AI_BACKEND` already says otherwise. Nothing here
/// ever picks a backend silently: the default is mistral.rs,
/// which resolves to "no model" until one is installed.
fn ai_config_from_env() -> AiConfig {
    let mut cfg = AiConfig::load_or_default();
    if std::env::var("ACM_AI_BACKEND").is_err() {
        if let Ok(v) = std::env::var("ACM_UI_BACKEND") {
            if let Ok(kind) = BackendKind::parse(&v) {
                cfg.backend = Some(kind);
            }
        }
    }
    cfg
}

/// Which backend answers chat, from the session's resolved
/// choice. The UI shows this next to the chat, so a refused or
/// local-summary answer is never mistaken for a model answer.
fn chat_backend_label_for(choice: &BackendChoice) -> String {
    match choice {
        BackendChoice::NoModel { .. } => {
            "no model installed — run: bash scripts/download-model.sh".into()
        }
        BackendChoice::Mistral { .. } => "mistral.rs (Qwen3-0.6B)".into(),
        BackendChoice::Ollama { model, .. } => format!("ollama ({model})"),
        BackendChoice::LocalExplicit => {
            "local (explicit — deterministic summary, not a model)".into()
        }
    }
}

fn storage_backend_label() -> &'static str {
    match detect_backend() {
        StorageBackend::Keychain => "keychain",
        StorageBackend::EncryptedFile => "encrypted_file",
    }
}

fn status_json(app: &App, ollama: bool) -> Value {
    let st = app.lock();
    let twin_id = st.twin.twin_id().0.clone();
    let memory_entries = st.memory.len();
    let summaries = st
        .memory
        .entries()
        .keys()
        .filter(|k| k.starts_with("turn.summary."))
        .count();
    let paired = load_paired_ids(&paired_path());
    let reminders_pending = st.reminders.iter().filter(|r| !r.done).count();
    let reminders_due = st
        .reminders
        .iter()
        .filter(|r| reminder_is_due(r, now_secs()))
        .count();
    let chat_messages = st.session.conversation().len();
    let mcp_running = st.mcp.is_some();
    let iroh = st.iroh_addr.map(|a| a.to_string());
    let lan_url = st.lan.and_then(|ip| {
        std::env::var("ACM_UI_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok())
            .map(|port| format!("http://{ip}:{port}"))
    });
    json!({
        "ok": true,
        "twin_id": twin_id,
        "assistant_name": ASSISTANT_NAME,
        "keychain_available": keychain_available(),
        "storage_backend": storage_backend_label(),
        "key_file": key_path().display().to_string(),
        "memory_entries": memory_entries,
        "summaries": summaries,
        "paired_devices": paired.len(),
        "chat_messages": chat_messages,
        "reminders_pending": reminders_pending,
        "reminders_due": reminders_due,
        "mcp_running": mcp_running,
        "ollama_reachable": ollama,
        "chat_backend": chat_backend_label_for(st.session.backend_choice()),
        "iroh_listening": iroh,
        "lan_url": lan_url,
        "uptime_secs": now_secs().saturating_sub(st.started_at),
        "version": "0.1.0",
    })
}

fn devices_json(app: &App) -> Value {
    let twin_id = app.twin_id();
    let (cap, ram_gb) = local_capability();
    let paired = load_paired_ids(&paired_path());
    let revoked: Vec<String> = {
        let st = app.lock();
        let (list, _) = RevocationList::collect_from_store(&st.memory, &st.twin.verifying_key());
        list.entries()
            .values()
            .filter_map(|e| e.public_key_hex.clone())
            .collect()
    };
    let paired_json: Vec<Value> = paired
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "name": format!("paired device {}", &id[..id.len().min(12)]),
                "trust": "paired",
                "revoked": revoked.iter().any(|r| r == id),
                // The capability travels in the peer's signed
                // manifest, which this node does not persist yet —
                // so until the peer connects and advertises it,
                // the honest value is "not advertised yet".
                "capability": null,
                "capability_note": "Not advertised yet — the peer shares its capability in its signed manifest when it connects.",
                "gpu": null,
            })
        })
        .collect();
    json!({
        "ok": true,
        "this_device": {
            "id": twin_id,
            "name": "This device",
            "trust": "paired",
            "revoked": false,
            "capability": {
                "device_name": cap.device_name,
                "cpu_cores": cap.cpu_cores,
                "ram_gb": ram_gb,
                "has_npu": cap.has_npu,
                "plugged_in": cap.plugged_in,
            },
            "capability_note": "Measured on this device just now.",
            "gpu": null,
            "gpu_note": "No GPU claim. GPU claims only count when they arrive in a Twin-signed manifest; nothing here probes hardware.",
        },
        "paired": paired_json,
    })
}

fn memory_json(app: &App) -> Value {
    let st = app.lock();
    let entries: Vec<Value> = st
        .memory
        .entries()
        .values()
        .map(|e| {
            let locality = format!("{:?}", st.memory.locality_of(&e.key)).to_lowercase();
            // MemoryLocality Debug is "OnDevice"/"Mesh"; render snake_case.
            let locality = match locality.as_str() {
                "ondevice" => "on_device",
                "mesh" => "mesh",
                other => other,
            };
            json!({
                "key": e.key,
                "value": e.value,
                "version": e.version,
                "device_id": e.device_id.0,
                "private": e.private,
                "locality": locality,
                "can_leave_for_paired": st.memory.can_leave_device(&e.key, TrustLevel::Paired),
                "can_leave_for_untrusted": st.memory.can_leave_device(&e.key, TrustLevel::Untrusted),
                "is_summary": e.key.starts_with("turn.summary."),
            })
        })
        .collect();
    json!({
        "ok": true,
        "twin_id": st.twin.twin_id().0,
        "entries": entries,
        "count": st.memory.len(),
        "note": "Entries are signed by the Twin. Private entries never sync to an untrusted peer; on-device entries never leave this device.",
    })
}

fn card_json(app: &App) -> Result<Value, Response> {
    let twin = app.twin();
    let card = twin_manifest_for_card(&twin)
        .and_then(|c| sign_agent_card(&twin, &c).map_err(|e| e.to_string()))
        .map_err(|e| Response::err(500, &format!("could not build the signed Agent Card: {e}")))?;
    let mut value = serde_json::to_value(&card)
        .map_err(|e| Response::err(500, &format!("could not serialise the Agent Card: {e}")))?;
    value["verified_against_twin_id"] = json!(twin.twin_id().0);
    Ok(json!({ "ok": true, "card": value }))
}

fn pairing_json(app: &App) -> Value {
    let mut st = app.lock();
    if let Some(p) = &st.pending_code {
        if now_secs().saturating_sub(p.since_unix) > PENDING_CODE_TTL_SECS {
            st.pending_code = None;
        }
    }
    let pending = st.pending_code.clone().map(|p| {
        json!({
            "code": p.code,
            "peer": p.peer,
            "since_unix": p.since_unix,
        })
    });
    json!({
        "ok": true,
        "pending_code": pending,
        "paired": load_paired_ids(&paired_path()),
        "note": "When another device dials this node, a fresh 6-digit pairing code appears here. Read it to the person at the other device — they type it to prove they are the one you expect. The code changes on every connection.",
    })
}

/// Both reminder stores, one list: reminders created on the
/// Reminders page (`reminders.json`, `source: "local"`) and
/// reminders created by chat (signed Twin Memory entries,
/// `source: "twin_memory"`). The two id namespaces never
/// collide (`rem-…` vs `<due>-<hash>`), so "mark done" can tell
/// them apart. Sorted by due time.
fn reminders_json(app: &App) -> Value {
    let st = app.lock();
    let now = now_secs();
    let mut list: Vec<Value> = st
        .reminders
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "text": r.text,
                "due_unix": r.due_unix,
                "created_unix": r.created_unix,
                "done": r.done,
                "due": reminder_is_due(r, now),
                "source": "local",
            })
        })
        .collect();
    let gate = ToolGate::new(DeviceId(st.twin.twin_id().0.clone()), TrustLevel::Paired);
    for r in list_reminders(&st.memory, &gate) {
        list.push(json!({
            "id": r.id,
            "text": r.text,
            "due_unix": r.due_secs,
            "created_unix": r.created_secs,
            "done": r.done,
            "due": !r.done && r.due_secs <= now,
            "source": "twin_memory",
        }));
    }
    list.sort_by_key(|v| v["due_unix"].as_u64().unwrap_or(u64::MAX));
    json!({ "ok": true, "reminders": list })
}

fn chat_history_json(app: &App) -> Value {
    let st = app.lock();
    let messages: Vec<Value> = st
        .session
        .conversation()
        .messages()
        .iter()
        .map(|m| {
            json!({
                "role": match m.role {
                    acm_ai::Role::User => "user",
                    acm_ai::Role::Assistant => "assistant",
                },
                "content": m.content,
            })
        })
        .collect();
    json!({
        "ok": true,
        "assistant_name": ASSISTANT_NAME,
        "messages": messages,
        "count": messages.len(),
        "backend": chat_backend_label_for(st.session.backend_choice()),
        "note": "History is saved on this device after every turn and survives a restart. It is not synced to other devices yet.",
    })
}

// ── Chat: thin endpoint over the real assistant ────────────────────
//
// The endpoint stays thin on purpose: one turn through the
// complete assistant session (`acm_ai::ChatSession`) — persona,
// conversation history, Twin Memory recall and the three tools
// (reminders, memory search, device routing), routed by the Twin
// first. The session is built once at startup (`App::load`) and
// lives in shared state; each turn hands it the shared Twin
// Memory store fresh and takes its copy back afterwards, so
// entries written directly (the Memory page) are visible to
// chat and the turn's signed summary lands in the shared store.
//
// The reply names the backend that answered on every turn, and
// tool use is visible as activity lines. A turn the session
// refuses — no model installed, a routing refusal, a tool that
// cannot do what was asked — is an HTTP 200 with `"ok": false`
// and the refusal as the `answer`: the chat pane shows the fix,
// not a bare error. Only an unexpected failure (the turn could
// not run at all) is a 500.

/// One visible tool step, rendered in the chat as it happens.
fn step(label: &str, detail: &str) -> Value {
    json!({"label": label, "detail": detail})
}

fn do_chat(app: &App, message: &str) -> Result<Value, String> {
    let message = message.trim().to_string();
    if message.is_empty() {
        return Err("message is empty".into());
    }
    if message.chars().count() > 4000 {
        return Err("message is too long (4000 characters max)".into());
    }
    let twin_id = app.twin_id();
    let task_id = {
        let mut st = app.lock();
        let id = format!("chat-{}", st.chat_seq);
        st.chat_seq += 1;
        id
    };
    let mut steps: Vec<Value> = vec![step(
        "Routing…",
        "private turn — only a paired device may run it",
    )];
    // One turn, under the lock: the session's backend call is
    // blocking, which is why the route runs it on a blocking
    // thread — a slow model call cannot stall the HTTP server.
    let (reply, persist_note, backend_label) = {
        let mut st = app.lock();
        let store_copy = st.memory.clone();
        st.session.replace_memory_store(store_copy);
        let reply = st.session.chat(ChatRequest::private(&message, &task_id));
        if let Some(store) = st.session.memory_store() {
            st.memory = store.clone();
        }
        let persist_note = st.session.last_persist_error().map(str::to_string);
        let backend_label = chat_backend_label_for(st.session.backend_choice());
        (reply, persist_note, backend_label)
    };
    // Persist Twin Memory; a save failure is reported, not hidden.
    // (The conversation itself is saved by the session after every
    // turn; a failure there comes back as `persist_note`.)
    let mut save_notes: Vec<String> = Vec::new();
    if let Err(e) = app.save_memory() {
        save_notes.push(e);
    }
    if let Some(e) = persist_note {
        save_notes.push(format!("could not save conversation history: {e}"));
    }
    if !save_notes.is_empty() {
        steps.push(step("Save warning", &save_notes.join("; ")));
    }
    match reply {
        Ok(r) => {
            for tool in &r.tools_used {
                let (label, detail) = match tool.as_str() {
                    "reminder" => ("Reminder", "reminder tool ran — needs no model"),
                    "memory_search" => (
                        "Searched Twin Memory",
                        "searched the signed store on this device",
                    ),
                    "route_work" => (
                        "Routed work",
                        "routed by Twin rules — private work stays paired",
                    ),
                    other => (other, "tool ran"),
                };
                steps.push(step(label, detail));
            }
            if !r.past_summaries_used.is_empty() {
                steps.push(step(
                    "Remembered from past chats",
                    &format!("{} past summaries in context", r.past_summaries_used.len()),
                ));
            }
            if !r.memories_used.is_empty() {
                steps.push(step(
                    "Used local memory",
                    &format!("{} memories grounded the answer", r.memories_used.len()),
                ));
            }
            match &r.device {
                Some(device) => steps.push(step("Answered", &format!("ran on {}", device.0))),
                None => steps.push(step("Answered on this device", "tool turn — no model run")),
            }
            if r.summary_report.is_some() {
                steps.push(step(
                    "Saving a summary to Twin Memory…",
                    "signed turn summary recorded",
                ));
            }
            if !r.due_reminders.is_empty() {
                steps.push(step(
                    "Reminders due",
                    &format!(
                        "{} due: {}",
                        r.due_reminders.len(),
                        r.due_reminders.join("; ")
                    ),
                ));
            }
            Ok(json!({
                "ok": true,
                "answer": r.answer,
                "backend": backend_label,
                "ran_on": r.device.map(|d| d.0).unwrap_or(twin_id),
                "memories_used": r.memories_used,
                "past_summaries_used": r.past_summaries_used,
                "tools_used": r.tools_used,
                "due_reminders": r.due_reminders,
                "summary_recorded": r.summary_report.is_some(),
                "steps": steps,
                "save_warnings": save_notes,
            }))
        }
        Err(e) => {
            // An expected, user-facing refusal: the message is the
            // answer, so the chat pane shows the fix. The refused
            // turn is not recorded in the conversation history —
            // the session never answers it — so it will not survive
            // a reload; the reply in front of the user is what
            // carries the fix.
            let (kind, short, msg) = match &e {
                ChatError::NoModel(m) => ("no_model", "no model installed", m.clone()),
                ChatError::Backend(e) => ("backend", "backend failed", e.to_string()),
                ChatError::Routing(e) => ("routing", "routing refused", e.to_string()),
                ChatError::Tool(e) => ("tool", "tool could not do that", e.to_string()),
            };
            steps.push(step("Could not answer", short));
            Ok(json!({
                "ok": false,
                "error_kind": kind,
                "answer": msg.clone(),
                "error": msg,
                "backend": backend_label,
                "ran_on": twin_id,
                "memories_used": [],
                "past_summaries_used": [],
                "tools_used": [],
                "due_reminders": [],
                "summary_recorded": false,
                "steps": steps,
                "save_warnings": save_notes,
            }))
        }
    }
}

// ── API: memory write, pairing, tasks, MCP, reminders ─────────────

fn memory_post(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (key, value, private) = match (|| {
        let key = field(&body, "key")?.to_string();
        let value = field(&body, "value")?.to_string();
        let private = body
            .get("private")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        Ok::<_, Response>((key, value, private))
    })() {
        Ok(t) => t,
        Err(r) => return r,
    };
    if key.len() > 128 {
        return Response::err(400, "key is too long (128 characters max)");
    }
    if value.chars().count() > 100_000 {
        return Response::err(400, "value is too long");
    }
    let twin = app.twin();
    let saved = {
        let mut st = app.lock();
        match st
            .memory
            .set(&twin, &key, &value, private, &DeviceId("this-node".into()))
        {
            Ok(entry) => json!({
                "key": entry.key,
                "value": entry.value,
                "version": entry.version,
                "private": entry.private,
            }),
            Err(e) => return Response::err(400, &format!("could not save memory: {e}")),
        }
    };
    if let Err(e) = app.save_memory() {
        return Response::err(500, &e);
    }
    Response::ok_json(json!({ "ok": true, "entry": saved }))
}

/// Open an iroh channel to a peer, with a bounded wait.
async fn open_peer_channel(
    twin: &TwinIdentity,
    peer_id: &EndpointId,
    addr: SocketAddr,
) -> Result<(IrohTransport, FramedChannel), String> {
    let transport = IrohTransport::open(&twin.signing_private_key_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let channel = tokio::time::timeout(
        Duration::from_secs(20),
        transport.open_channel(acm_net::peer_addr(*peer_id, &[addr])),
    )
    .await
    .map_err(|_| "timed out connecting to the peer (is it listening?)".to_string())?
    .map_err(|e| {
        format!("connect failed: {e} (is the listener running, and is the address right?)")
    })?;
    Ok((transport, channel))
}

/// The sender side of pairing, with the code supplied by the UI
/// instead of read from stdin: hello, nonce challenge, then code +
/// signed handshake proving this Twin holds its key.
async fn sender_pair_with_code(
    channel: &mut FramedChannel,
    twin: &TwinIdentity,
    code: &str,
) -> Result<(), String> {
    let twin_id = twin.twin_id().0.clone();
    channel
        .send_frame(json!({"hello": twin_id}).to_string().as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let nonce = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) if frame.len() == 32 => frame,
        Some(_) => return Err("listener sent a bad nonce challenge".into()),
        None => return Err("listener closed the connection".into()),
    };
    let nonce32: [u8; 32] = nonce.try_into().unwrap();
    let handshake = SignedHandshake {
        device_id: DeviceId(twin_id.clone()),
        public_key: twin.public_key_bytes(),
        nonce: nonce32,
        signature: twin.sign_bytes(&nonce32),
    };
    channel
        .send_frame(
            json!({
                "code": code,
                "device_id": handshake.device_id.0,
                "public_key": handshake.public_key.to_vec(),
                "nonce": handshake.nonce.to_vec(),
                "signature": handshake.signature,
            })
            .to_string()
            .as_bytes(),
        )
        .await
        .map_err(|e| e.to_string())?;
    let auth_result = match channel.recv_frame().await.map_err(|e| e.to_string())? {
        Some(frame) => frame,
        None => return Err("listener closed the connection during pairing".into()),
    };
    let auth_json: Value =
        serde_json::from_slice(&auth_result).map_err(|e| format!("bad auth reply: {e}"))?;
    if auth_json["status"] != "ok" {
        return Err(format!(
            "pairing rejected: {}",
            auth_json["reason"].as_str().unwrap_or("?")
        ));
    }
    Ok(())
}

async fn pair_post(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (peer_str, addr_str, code) = match (|| {
        Ok::<_, Response>((
            field(&body, "endpoint_id")?.to_string(),
            field(&body, "address")?.to_string(),
            field(&body, "code")?.to_string(),
        ))
    })() {
        Ok(t) => t,
        Err(r) => return r,
    };
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Response::err(400, "pairing code must be 6 digits");
    }
    let peer_id: EndpointId = match peer_str.parse() {
        Ok(id) => id,
        Err(e) => return Response::err(400, &format!("bad endpoint id: {e}")),
    };
    let addr: SocketAddr = match addr_str.parse() {
        Ok(a) => a,
        Err(e) => return Response::err(400, &format!("bad socket address: {e}")),
    };
    let twin = app.twin();
    let (transport, mut channel) = match open_peer_channel(&twin, &peer_id, addr).await {
        Ok(t) => t,
        Err(e) => return Response::err(502, &e),
    };
    let result = sender_pair_with_code(&mut channel, &twin, &code).await;
    let _ = channel.finish();
    transport.close().await;
    match result {
        Ok(()) => {
            note_paired(&paired_path(), &peer_str);
            Response::ok_json(json!({
                "ok": true,
                "paired": peer_str,
                "note": "Paired. Private tasks may now be routed to this device.",
            }))
        }
        Err(e) => Response::err(403, &e),
    }
}

async fn task_post(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (device_id, text, code) = match (|| {
        Ok::<_, Response>((
            field(&body, "device_id")?.to_string(),
            field(&body, "text")?.to_string(),
            body.get("code")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string(),
        ))
    })() {
        Ok(t) => t,
        Err(r) => return r,
    };
    let twin = app.twin();
    let twin_id = twin.twin_id().0.clone();
    let devices = known_devices(&twin_id);

    // This device: run locally, through the same routing rules.
    if device_id == twin_id || device_id == "this-node" {
        let task = AiTask {
            id: format!("ui-{}", now_secs()),
            prompt: text,
            sensitivity: Sensitivity::Private,
            kind: AiKind::Summarise,
            model: None,
        };
        return match run_ai_task(&task, &devices, &LocalBackend) {
            Ok(result) => Response::ok_json(json!({
                "ok": true,
                "ran_on": result.device.0,
                "output": result.output,
                "via": "local",
            })),
            Err(e) => Response::err(400, &format!("task refused by routing: {e}")),
        };
    }

    // Another device: it must be paired, and the peer shows a fresh
    // pairing code for this connection — the UI asks for it, because
    // a task must never be sent to a device that has not just proved
    // it is the one you expect.
    if !load_paired_ids(&paired_path())
        .iter()
        .any(|p| p == &device_id)
    {
        return Response::err(
            400,
            "that device is not paired — pair it first on the Devices page",
        );
    }
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Response::err(
            400,
            "enter the 6-digit pairing code shown on the other device",
        );
    }
    let peer_id: EndpointId = match device_id.parse() {
        Ok(id) => id,
        Err(e) => return Response::err(400, &format!("bad endpoint id: {e}")),
    };
    let addr_str = match field(&body, "address") {
        Ok(a) => a.to_string(),
        Err(_) => {
            return Response::err(
                400,
                "enter the other device's socket address (shown on its Devices page)",
            )
        }
    };
    let addr: SocketAddr = match addr_str.parse() {
        Ok(a) => a,
        Err(e) => return Response::err(400, &format!("bad socket address: {e}")),
    };
    let (transport, mut channel) = match open_peer_channel(&twin, &peer_id, addr).await {
        Ok(t) => t,
        Err(e) => return Response::err(502, &e),
    };
    let outcome: Result<Value, String> = async {
        sender_pair_with_code(&mut channel, &twin, &code).await?;
        let task = Task {
            id: format!("ui-{}", now_secs()),
            sensitivity: Sensitivity::Private,
            payload: text,
        };
        channel
            .send_frame(
                serde_json::to_vec(&task)
                    .map_err(|e| e.to_string())?
                    .as_slice(),
            )
            .await
            .map_err(|e| e.to_string())?;
        let reply = match channel.recv_frame().await.map_err(|e| e.to_string())? {
            Some(frame) => frame,
            None => return Err("peer closed the connection before replying".into()),
        };
        serde_json::from_slice::<Value>(&reply).map_err(|e| format!("bad reply: {e}"))
    }
    .await;
    let _ = channel.finish();
    transport.close().await;
    match outcome {
        Ok(reply) => Response::ok_json(json!({
            "ok": true,
            "ran_on": device_id,
            "reply": reply,
            "via": "peer",
        })),
        Err(e) => Response::err(502, &e),
    }
}

// ── MCP: start/stop the real `mcp-serve` process ───────────────────

fn mcp_json(app: &App) -> Value {
    let st = app.lock();
    match &st.mcp {
        Some(proc) => {
            let log: Vec<String> = proc
                .log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .into();
            json!({
                "ok": true,
                "running": true,
                "pid": proc.child.id(),
                "log": log,
                "note": "The MCP server speaks JSON-RPC 2.0 on stdio (protocol 2025-06-18) with the Twin gate first. Start it here to keep it running; a local MCP client spawns it the same way.",
            })
        }
        None => json!({
            "ok": true,
            "running": false,
            "pid": null,
            "log": [],
            "note": "The MCP server is off. Turning it on starts the real `node mcp-serve` process.",
        }),
    }
}

fn mcp_set(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let enabled = body
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if enabled {
        let already_running = app.lock().mcp.is_some();
        if already_running {
            return Response::ok_json(mcp_json(app));
        }
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => return Response::err(500, &format!("cannot find this binary: {e}")),
        };
        let mut child = match Command::new(exe)
            .arg("mcp-serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return Response::err(500, &format!("could not start mcp-serve: {e}")),
        };
        let log: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stdout) = child.stdout.take() {
            let log = log.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
                            log.push_back(line.trim_end().to_string());
                            while log.len() > 50 {
                                log.pop_front();
                            }
                        }
                    }
                }
            });
        }
        app.lock().mcp = Some(McpProc { child, log });
        Response::ok_json(mcp_json(app))
    } else {
        let mut proc = app.lock().mcp.take();
        if let Some(proc) = proc.as_mut() {
            let _ = proc.child.kill();
            let _ = proc.child.wait();
        }
        Response::ok_json(mcp_json(app))
    }
}

fn reminder_post(app: &App, req: &Request) -> Response {
    let body = match json_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let (text, due_unix) = match (|| {
        let text = field(&body, "text")?.to_string();
        let due = body
            .get("due_unix")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| Response::err(400, "missing field: due_unix"))?;
        Ok::<_, Response>((text, due))
    })() {
        Ok(t) => t,
        Err(r) => return r,
    };
    let id = format!("rem-{}-{}", now_secs(), {
        let st = app.lock();
        st.reminders.len() + 1
    });
    {
        let mut st = app.lock();
        st.reminders.push(Reminder {
            id: id.clone(),
            text: text.clone(),
            due_unix,
            created_unix: now_secs(),
            done: false,
        });
    }
    if let Err(e) = app.save_reminders() {
        return Response::err(500, &e);
    }
    Response::ok_json(
        json!({ "ok": true, "reminder": {"id": id, "text": text, "due_unix": due_unix, "done": false} }),
    )
}

fn reminder_done(app: &App, id: &str) -> Response {
    let found = {
        let mut st = app.lock();
        let mut found = false;
        for r in st.reminders.iter_mut() {
            if r.id == id {
                r.done = true;
                found = true;
            }
        }
        found
    };
    if found {
        if let Err(e) = app.save_reminders() {
            return Response::err(500, &e);
        }
        return Response::ok_json(json!({ "ok": true, "done": id }));
    }
    // Not a local reminder: try the Twin Memory reminders
    // (created by chat). The next chat turn re-syncs the
    // session's copy from this shared store, so marking done
    // here is visible to chat too.
    let twin = app.twin();
    let twin_id = twin.twin_id().0.clone();
    let completed = {
        let mut st = app.lock();
        let gate = ToolGate::new(DeviceId(twin_id.clone()), TrustLevel::Paired);
        complete_reminder(&twin, &mut st.memory, &DeviceId(twin_id), &gate, id)
    };
    match completed {
        Ok(_) => {
            if let Err(e) = app.save_memory() {
                return Response::err(500, &e);
            }
            Response::ok_json(json!({ "ok": true, "done": id }))
        }
        Err(_) => Response::err(404, "no reminder with that id"),
    }
}

// ── Router ─────────────────────────────────────────────────────────

async fn dispatch(app: &App, req: &Request) -> Response {
    let path = req.path.as_str();
    match (req.method.as_str(), path) {
        ("GET", "/") => Response::text(
            200,
            "text/html; charset=utf-8",
            include_str!("../ui/index.html").to_string(),
        ),
        ("GET", "/styles.css") => Response::text(
            200,
            "text/css; charset=utf-8",
            include_str!("../ui/styles.css").to_string(),
        ),
        ("GET", "/app.js") => Response::text(
            200,
            "text/javascript; charset=utf-8",
            include_str!("../ui/app.js").to_string(),
        ),
        ("GET", "/api/health") => Response::ok_json(json!({ "ok": true })),
        ("GET", "/api/status") => Response::ok_json(status_json(app, ollama_reachable().await)),
        ("GET", "/api/devices") => Response::ok_json(devices_json(app)),
        ("GET", "/api/memory") => Response::ok_json(memory_json(app)),
        ("POST", "/api/memory") => memory_post(app, req),
        ("GET", "/api/card") => match card_json(app) {
            Ok(v) => Response::ok_json(v),
            Err(r) => r,
        },
        ("GET", "/api/pairing") => Response::ok_json(pairing_json(app)),
        ("POST", "/api/pair") => pair_post(app, req).await,
        ("POST", "/api/tasks") => task_post(app, req).await,
        ("GET", "/api/mcp") => Response::ok_json(mcp_json(app)),
        ("POST", "/api/mcp") => mcp_set(app, req),
        ("GET", "/api/reminders") => Response::ok_json(reminders_json(app)),
        ("POST", "/api/reminders") => reminder_post(app, req),
        ("GET", "/api/chat/history") => Response::ok_json(chat_history_json(app)),
        ("POST", "/api/chat") => {
            let body = match json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let message = match field(&body, "message") {
                Ok(m) => m.to_string(),
                Err(r) => return r,
            };
            let app = app.clone();
            match tokio::task::spawn_blocking(move || do_chat(&app, &message)).await {
                Ok(Ok(value)) => Response::ok_json(value),
                Ok(Err(e)) => Response::err(500, &e),
                Err(e) => Response::err(500, &format!("chat task failed: {e}")),
            }
        }
        ("POST", _) if path.starts_with("/api/reminders/") && path.ends_with("/done") => {
            let id = path
                .trim_start_matches("/api/reminders/")
                .trim_end_matches("/done")
                .trim_end_matches('/');
            reminder_done(app, id)
        }
        ("GET", "/favicon.ico") => Response::text(204, "text/plain", String::new()),
        _ => Response::err(404, "no such route"),
    }
}

async fn handle_conn(mut stream: TcpStream, app: App) {
    let req = match read_request(&mut stream).await {
        Ok(Some(req)) => req,
        Ok(None) => return,
        Err(e) => {
            let _ = write_response(&mut stream, &Response::err(400, &e)).await;
            return;
        }
    };
    let resp = dispatch(&app, &req).await;
    let _ = write_response(&mut stream, &resp).await;
}

/// Serve HTTP forever on an already-bound listener. Split out so
/// tests can bind an ephemeral port and drive the real server.
pub async fn serve_listener(listener: TcpListener, app: App) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let app = app.clone();
                tokio::spawn(handle_conn(stream, app));
            }
            Err(_) => continue,
        }
    }
}

// ── Peer listener: pairing + one task per connection ───────────────
//
// Mirrors `run_listen` in `node.rs`, except the pairing code for the
// connection is stored in shared state so the UI can show it live.
// The pairing itself is the same: hello check, fresh code + nonce,
// code + signed handshake, binding the handshake to the
// TLS-authenticated endpoint id (via `authenticate` in `node.rs`).

async fn handle_peer_connection(app: App, mut channel: FramedChannel) {
    let remote = channel.remote_id();
    let twin = app.twin();
    let twin_id = twin.twin_id().0.clone();

    let hello = match channel.recv_frame().await {
        Ok(Some(frame)) => frame,
        _ => return,
    };
    let hello_id = serde_json::from_slice::<Value>(&hello)
        .ok()
        .and_then(|v| v.get("hello")?.as_str().map(String::from));
    if hello_id.as_deref() != Some(remote.to_string().as_str()) {
        let _ = channel
            .send_frame(
                json!({"status":"rejected","reason":"hello id does not match the authenticated endpoint id"})
                    .to_string()
                    .as_bytes(),
            )
            .await;
        return;
    }

    let session = PairingSession::start();
    {
        let mut st = app.lock();
        st.pending_code = Some(PendingCode {
            code: session.code_display().to_string(),
            since_unix: now_secs(),
            peer: remote.to_string(),
        });
    }
    println!(
        "pairing code (type it on the sender): {}",
        session.code_display()
    );
    let nonce = fresh_nonce();
    if channel.send_frame(&nonce).await.is_err() {
        let mut st = app.lock();
        st.pending_code = None;
        return;
    }
    let authed = tokio::time::timeout(Duration::from_secs(120), async {
        let auth = match channel.recv_frame().await {
            Ok(Some(frame)) => frame,
            _ => return false,
        };
        let reply = authenticate(&session, &auth, &remote);
        let ok = reply["status"] == "ok";
        let _ = channel.send_frame(reply.to_string().as_bytes()).await;
        ok
    })
    .await
    .unwrap_or(false);
    {
        let mut st = app.lock();
        st.pending_code = None;
    }
    if !authed {
        return;
    }
    note_paired(&paired_path(), &remote.to_string());

    let task_frame = match channel.recv_frame().await {
        Ok(Some(frame)) => frame,
        _ => return,
    };
    let task: Task = match serde_json::from_slice(&task_frame) {
        Ok(t) => t,
        Err(e) => {
            let _ = channel
                .send_frame(
                    json!({"status":"error","reason":format!("bad task: {e}")})
                        .to_string()
                        .as_bytes(),
                )
                .await;
            return;
        }
    };
    let known = known_devices(&twin_id);
    let ai = AiTask {
        id: task.id.clone(),
        prompt: task.payload.clone(),
        sensitivity: task.sensitivity,
        kind: AiKind::Summarise,
        model: None,
    };
    match run_ai_task(&ai, &known, &LocalBackend) {
        Ok(result) => {
            let _ = channel
                .send_frame(
                    json!({"status":"ok","ran_on":result.device.0,"output":result.output})
                        .to_string()
                        .as_bytes(),
                )
                .await;
        }
        Err(e) => {
            let _ = channel
                .send_frame(
                    json!({"status":"error","reason":e.to_string()})
                        .to_string()
                        .as_bytes(),
                )
                .await;
        }
    }
    let _ = channel.finish();
}

async fn run_peer_listener(app: App) {
    let twin = app.twin();
    let port: u16 = std::env::var("ACM_UI_IROH_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let transport =
        match IrohTransport::open_with_port(&twin.signing_private_key_bytes(), port).await {
            Ok(t) => t,
            Err(e) => {
                eprintln!("ui: peer listener failed to start: {e}");
                return;
            }
        };
    {
        let mut st = app.lock();
        st.iroh_addr = first_ip_addr(&transport);
    }
    loop {
        match transport.accept_channel().await {
            Ok(channel) => {
                let app = app.clone();
                tokio::spawn(handle_peer_connection(app, channel));
            }
            Err(_) => continue,
        }
    }
}

/// Host for the UI, from `ACM_UI_HOST` (default `127.0.0.1`).
/// Anything other than loopback is the operator's explicit choice;
/// `run_ui` prints the trust implication when it happens.
pub fn ui_host_from_env() -> IpAddr {
    std::env::var("ACM_UI_HOST")
        .ok()
        .and_then(|h| h.parse().ok())
        .unwrap_or(IpAddr::from([127, 0, 0, 1]))
}

pub fn ui_port_from_env() -> u16 {
    std::env::var("ACM_UI_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

/// Start the UI: load the Twin and its stores, start the peer
/// listener, then serve HTTP until stopped.
pub async fn run_ui(port: u16, host: IpAddr) -> Result<(), String> {
    let state = App::load()?;
    let app = App {
        inner: Arc::new(Mutex::new(state)),
    };
    let twin_id = app.twin_id();
    tokio::spawn(run_peer_listener(app.clone()));
    let listener = TcpListener::bind((host, port))
        .await
        .map_err(|e| format!("cannot listen on {host}:{port}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    println!("ACM Twin — local app");
    println!("  Twin id: {twin_id}");
    println!("  open: http://{}:{}", bound.ip(), bound.port());
    if !bound.ip().is_loopback() {
        println!("  WARNING: bound to a non-loopback address. Anyone on this network who can reach this port can use the app — same-network only, paired devices only. Bind 127.0.0.1 unless you need a phone on the same home network to reach it.");
    } else if let Some(lan) = app.lock().lan {
        println!("  from another device on this home network, set ACM_UI_HOST=0.0.0.0 and open http://{lan}:{port}");
    }
    println!(
        "  Twin key: {} (created on first run, mode 0600)",
        key_path().display()
    );
    println!("  stop with Ctrl-C.");
    serve_listener(listener, app).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_twin::verify_signed_card;

    static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "acm-ui-test-{tag}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Point the Twin key (and the memory / paired / assistant /
    /// reminder files derived from it) at a fresh temp dir, and hold
    /// the lock so no other test moves the env var mid-test. The
    /// assistant runs on the explicit local backend in tests: the
    /// product default (mistral.rs) refuses chat with no model
    /// installed, which is tested separately below.
    fn use_temp_home(tag: &str) -> (std::sync::MutexGuard<'static, ()>, PathBuf) {
        let guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir(tag);
        std::env::set_var("ACM_TWIN_KEY", dir.join("twin.key"));
        std::env::set_var("ACM_AI_BACKEND", "local");
        std::env::remove_var("ACM_MODEL_DIR");
        (guard, dir)
    }

    #[test]
    fn reminder_due_logic() {
        let now = 1_700_000_000;
        let due = Reminder {
            id: "r1".into(),
            text: "x".into(),
            due_unix: now - 10,
            created_unix: now - 100,
            done: false,
        };
        assert!(reminder_is_due(&due, now));
        let done = Reminder {
            done: true,
            ..due.clone()
        };
        assert!(!reminder_is_due(&done, now));
        let future = Reminder {
            due_unix: now + 600,
            ..due
        };
        assert!(!reminder_is_due(&future, now));
    }

    #[test]
    fn find_subslice_finds_headers_end() {
        assert_eq!(find_subslice(b"a\r\n\r\nb", b"\r\n\r\n"), Some(1));
        assert_eq!(find_subslice(b"abc", b"\r\n\r\n"), None);
    }

    #[test]
    fn local_capability_reports_real_cores() {
        let (cap, _ram) = local_capability();
        assert!(cap.cpu_cores >= 1);
        assert_eq!(cap.device_name, "this-node");
        assert!(!cap.has_npu);
    }

    // --- End-to-end: the real server over a real socket -----------

    fn http_raw(port: u16, request: &str) -> (u16, String) {
        use std::io::{Read, Write};
        use std::net::TcpStream as StdStream;
        let mut stream = StdStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw).into_owned();
        let status: u16 = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (status, body)
    }

    fn http_get(port: u16, path: &str) -> (u16, String) {
        http_raw(
            port,
            &format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
        )
    }

    fn http_post(port: u16, path: &str, body: &str) -> (u16, String) {
        http_raw(
            port,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    // The env var must stay pointed at the temp dir for the whole
    // test (handlers re-read it on every request), so the guard is
    // deliberately held across awaits. These tests run on the
    // current-thread runtime, so no other task can interleave here.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread")]
    async fn ui_serves_real_data_end_to_end() {
        let (_guard, dir) = use_temp_home("e2e");
        let app = App {
            inner: Arc::new(Mutex::new(App::load().unwrap())),
        };
        let twin_id = app.twin_id();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_listener(listener, app.clone()));
        let run = move || {
            // The index page is the real app shell.
            let (status, body) = http_get(port, "/");
            assert_eq!(status, 200);
            assert!(body.contains("ACM Twin"));
            assert!(body.contains("Guy"));

            // Status: the real Twin id, real counts, all empty.
            // The test backend is the explicit local one, and the
            // status names it honestly.
            let (status, body) = http_get(port, "/api/status");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["twin_id"], twin_id);
            assert_eq!(v["memory_entries"], 0);
            assert_eq!(v["paired_devices"], 0);
            assert_eq!(v["chat_messages"], 0);
            assert!(v["keychain_available"].is_boolean());
            assert_eq!(
                v["chat_backend"],
                "local (explicit — deterministic summary, not a model)"
            );

            // Devices: this device is the Twin, with real core count.
            let (status, body) = http_get(port, "/api/devices");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["this_device"]["id"], twin_id);
            assert!(
                v["this_device"]["capability"]["cpu_cores"]
                    .as_u64()
                    .unwrap()
                    >= 1
            );
            assert!(v["paired"].as_array().unwrap().is_empty());

            // Memory: empty, then a real signed entry round-trips.
            let (status, body) = http_post(
                port,
                "/api/memory",
                r#"{"key":"pref.tone","value":"warm","private":false}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["entry"]["key"], "pref.tone");
            assert_eq!(v["entry"]["version"], 1);
            let (status, body) = http_get(port, "/api/memory");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["count"], 1);
            assert_eq!(v["entries"][0]["value"], "warm");

            // Agent Card: signed, and the signature verifies
            // against this Twin.
            let (status, body) = http_get(port, "/api/card");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["card"]["name"], "Guy");
            let signed: acm_twin::SignedAgentCard =
                serde_json::from_value(v["card"].clone()).unwrap();
            assert!(verify_signed_card(&signed, Some(&twin_id)).is_ok());

            // Chat: a real assistant turn through the wired
            // ChatSession — persona, history, Twin Memory recall —
            // with visible tool steps, then the history persists.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"Summarise what Twin Memory is for"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["answer"].as_str().unwrap().contains("[local summary]"));
            // The routed device is this Twin: known_devices() names
            // the local device by its Twin id.
            assert_eq!(v["ran_on"], twin_id);
            assert!(v["summary_recorded"].as_bool().unwrap());
            assert!(v["tools_used"].as_array().unwrap().is_empty());
            assert!(v["backend"].as_str().unwrap().contains("local"));
            assert!(!v["steps"].as_array().unwrap().is_empty());
            let (status, body) = http_get(port, "/api/chat/history");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["count"], 2);
            assert_eq!(v["messages"][0]["role"], "user");

            // A summary of that turn is now in Twin Memory.
            let (status, body) = http_get(port, "/api/memory");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["count"].as_u64().unwrap() >= 2);
            assert!(v["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["key"].as_str().unwrap().starts_with("turn.summary.")));

            // Reminders: the chat tool creates a real signed one in
            // Twin Memory, the Reminders page lists it (merged with
            // the local file store), and marking it done works
            // through the same merged endpoint.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"Remind me to check the oven in 10 minutes"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["tools_used"], json!(["reminder"]));
            assert!(v["answer"].as_str().unwrap().contains("check the oven"));
            let (status, body) = http_get(port, "/api/reminders");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            let reminders = v["reminders"].as_array().unwrap();
            assert_eq!(reminders.len(), 1);
            assert_eq!(reminders[0]["text"], "check the oven");
            assert_eq!(reminders[0]["source"], "twin_memory");
            assert_eq!(reminders[0]["done"], false);
            // The reminder is a signed Twin Memory entry too.
            let (status, body) = http_get(port, "/api/memory");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["key"].as_str().unwrap().starts_with("reminder.")));
            // "What reminders do I have?" lists pending ones, not
            // just the due ones.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"What reminders do I have?"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["tools_used"], json!(["reminder"]));
            assert!(v["answer"].as_str().unwrap().contains("check the oven"));
            // Mark it done through the merged endpoint.
            let id = reminders[0]["id"].as_str().unwrap();
            let (status, body) = http_post(port, &format!("/api/reminders/{id}/done"), "{}");
            assert_eq!(status, 200, "{body}");
            let (status, body) = http_get(port, "/api/reminders");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["reminders"][0]["done"], true);

            // Routing tool: private model work stays on this Twin.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"Which device should run this model summary?"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["tools_used"], json!(["route_work"]));
            assert!(v["answer"].as_str().unwrap().contains("this-node"));
            assert!(v["answer"]
                .as_str()
                .unwrap()
                .contains("Private work stays on paired devices"));

            // "What do you remember?" lists the real store.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"What do you remember about me?"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["tools_used"], json!(["memory_search"]));
            assert!(v["answer"].as_str().unwrap().contains("pref.tone"));

            // Unknown routes and bad input are honest errors, not
            // fake pages.
            let (status, _) = http_get(port, "/api/nope");
            assert_eq!(status, 404);
            let (status, body) = http_post(port, "/api/chat", r#"{"message":""}"#);
            assert_eq!(status, 400, "{body}");
            let (status, _) = http_post(port, "/api/chat", "not json");
            assert_eq!(status, 400);

            // MCP is off until asked.
            let (status, body) = http_get(port, "/api/mcp");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["running"], false);
        };
        let outcome = tokio::task::spawn_blocking(run).await;
        server.abort();
        outcome.unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread")]
    async fn chat_history_survives_reload() {
        let (_guard, dir) = use_temp_home("reload");
        let app = App {
            inner: Arc::new(Mutex::new(App::load().unwrap())),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_listener(listener, app.clone()));
        let run = move || {
            let (status, _) = http_post(port, "/api/chat", r#"{"message":"Hello there"}"#);
            assert_eq!(status, 200);
        };
        tokio::task::spawn_blocking(run).await.unwrap();
        server.abort();
        // A fresh App on the same files loads the saved history.
        let again = App {
            inner: Arc::new(Mutex::new(App::load().unwrap())),
        };
        assert_eq!(again.lock().session.conversation().len(), 2);
        // And the turn summary survived in Twin Memory too.
        assert!(again
            .lock()
            .memory
            .entries()
            .keys()
            .any(|k| k.starts_with("turn.summary.")));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread")]
    async fn chat_without_model_refuses_with_the_fix() {
        // The product default: mistral.rs, with no model installed.
        // Chat is refused with the one command that fixes it, while
        // the tools still work — never answered as if a model were
        // there.
        let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("nomodel");
        std::env::set_var("ACM_TWIN_KEY", dir.join("twin.key"));
        std::env::set_var("ACM_AI_BACKEND", "mistral");
        std::env::set_var("ACM_MODEL_DIR", dir.join("no-such-model-dir"));
        let app = App {
            inner: Arc::new(Mutex::new(App::load().unwrap())),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_listener(listener, app.clone()));
        let run = move || {
            // Status names the missing model honestly.
            let (status, body) = http_get(port, "/api/status");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert!(v["chat_backend"]
                .as_str()
                .unwrap()
                .contains("no model installed"));

            // Plain chat is refused, HTTP 200, with the fix.
            let (status, body) = http_post(port, "/api/chat", r#"{"message":"Hello there"}"#);
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["ok"], false);
            assert_eq!(v["error_kind"], "no_model");
            assert!(v["answer"]
                .as_str()
                .unwrap()
                .contains("bash scripts/download-model.sh"));
            // The refused turn is not recorded as history.
            let (status, body) = http_get(port, "/api/chat/history");
            assert_eq!(status, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["count"], 0);

            // Tools still work with no model.
            let (status, body) = http_post(
                port,
                "/api/chat",
                r#"{"message":"Remind me to water the plants in 30 minutes"}"#,
            );
            assert_eq!(status, 200, "{body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["ok"], true);
            assert_eq!(v["tools_used"], json!(["reminder"]));
            assert!(v["answer"].as_str().unwrap().contains("water the plants"));
        };
        let outcome = tokio::task::spawn_blocking(run).await;
        server.abort();
        outcome.unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
