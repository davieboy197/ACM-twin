//! An MCP server for the Twin: the Twin's tools, spoken over the
//! Model Context Protocol.
//!
//! The server speaks MCP **2025-06-18** (the latest version in the
//! official specification, verified against
//! `modelcontextprotocol.io/specification/2025-06-18` and the
//! matching TypeScript schema on 2026-12-07), as JSON-RPC 2.0 over
//! **stdio** — newline-delimited JSON on stdin/stdout, one message
//! per line, no embedded newlines. There is no network listener,
//! no API key, no cloud: the client launches this server as a local
//! subprocess, and that is the whole transport.
//!
//! Protocol facts implemented here, all from the 2025-06-18 spec:
//! - `initialize` handshake: the client sends `protocolVersion`,
//!   `capabilities` and `clientInfo`; the server answers with the
//!   version it supports (`2025-06-18`), its capabilities
//!   (`tools`, no `listChanged`), `serverInfo`, and instructions.
//!   If the client asks for another version, the server still
//!   answers `2025-06-18` — the spec says the server MUST respond
//!   with another version it supports, and this is the only one.
//! - `ping` returns an empty result. `tools/list` returns the five
//!   tools with their JSON Schemas. `tools/call` runs one.
//! - Tool results carry both `content` (a text block with the
//!   serialized JSON) and `structuredContent`, as the spec says a
//!   tool returning structured content SHOULD do.
//! - Two error channels, exactly as the spec draws them: protocol
//!   errors are JSON-RPC errors (`-32700` parse, `-32600` invalid
//!   request, `-32601` method not found, `-32602` invalid params —
//!   including unknown tools, per the spec's own example — `-32603`
//!   internal), while tool execution failures are results with
//!   `isError: true`, so the caller can see the failure and
//!   self-correct.
//! - Notifications (no `id`) get no response. `notifications/initialized`
//!   and `notifications/cancelled` are accepted and ignored.
//! - `initialize` must come first: `tools/list` and `tools/call`
//!   before it are refused with `-32602`. (`ping` is exempt, as the
//!   spec allows pings before initialization completes.)
//!
//! # The Twin gate
//!
//! MCP itself has no authentication — the spec delegates that to
//! the host. This server adds its own, in the one place the spec
//! explicitly leaves open: `params._meta` accepts extra keys
//! (`[key: string]: unknown` in the 2025-06-18 schema), so every
//! `tools/call` must carry a signed identity proof in
//! `params._meta.twin_identity`: an [`acm_core::identity::SignedCapability`]
//! (device id, public key, capability advertisement, Ed25519
//! signature). The gate verifies the signature — real Ed25519, via
//! `acm-core`'s public API — checks the device id is the hex of the
//! public key, and looks the device up in the server's paired-device
//! list for its trust level. A missing, malformed or
//! badly-signed proof is a protocol error (`-32002`, in the
//! JSON-RPC server-defined range): the call never reaches a tool.
//! An unknown device is treated as `Untrusted`, never as paired.
//!
//! On top of the gate, each tool enforces the Twin's Private/Public
//! rules: a Private task or a private memory write from an
//! untrusted caller is refused at the gate, before any prompt or
//! value is routed or stored — an error, never a leak. A private
//! memory read by an untrusted caller returns "not found", the same
//! answer as a missing key, so the caller cannot even probe whether
//! a private key exists.
//!
//! # What this crate cannot do, stated plainly
//!
//! `acm-ai` does not depend on `acm-twin` (and this file may not add
//! the dependency), so two pieces are seams for the coordinator
//! (`acm-node`, which does depend on `acm-twin`) rather than
//! implementations here:
//! - **Twin Memory.** The tools read and write through
//!   [`McpMemoryStore`]; the built-in store is
//!   [`InMemoryTwinMemory`], a versioned in-memory store with the
//!   same privacy rules as `TwinMemoryStore` (private entries never
//!   reach an untrusted peer) but without signed entries —
//!   signature verification of memory entries lives in `acm-twin`.
//!   The coordinator can swap in an adapter over the real
//!   `TwinMemoryStore` without changing the tools.
//! - **Presence attestation.** `twin_attest_presence` performs every
//!   structural check from `acm-twin::attestation::verify_attestation`
//!   (known method label, attester is its own owner, not revoked,
//!   attesting device paired, within its validity window) and then
//!   verifies the signature through [`AttestationVerifier`]. The
//!   default verifier, [`NoSignatureVerifier`], refuses: `acm-ai`
//!   has no Ed25519 dependency, so it cannot verify an attestation
//!   signature and will not claim to. The coordinator wires in the
//!   real `acm-twin` verifier. An attestation this server accepts
//!   has therefore passed the full check; one it cannot fully check
//!   is an error, not a quiet pass.
//!
//! Identity verification itself is real here, not a seam: the gate
//! and `twin_verify_identity` both use `SignedCapability::verify()`
//! from `acm-core`, which is Ed25519 over the capability payload.
//! A signature proves key possession, not trust — trust comes only
//! from the paired-device list, as everywhere else in this repo.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use acm_core::device::{DeviceId, TrustLevel};
use acm_core::identity::SignedCapability;
use acm_core::task::{KnownDevice, Sensitivity};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

use crate::backend::AiBackend;
use crate::local::LocalBackend;
use crate::task::{run_ai_task, AiKind, AiTask};

/// The MCP protocol version this server speaks, from the official
/// 2025-06-18 specification (`LATEST_PROTOCOL_VERSION` in the
/// spec's TypeScript schema).
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

/// This server's name and version, reported in `serverInfo`.
pub const MCP_SERVER_NAME: &str = "acm-twin";
pub const MCP_SERVER_VERSION: &str = "0.1.0";

// Standard JSON-RPC 2.0 error codes, as defined in the 2025-06-18
// schema (`PARSE_ERROR`, `INVALID_REQUEST`, `METHOD_NOT_FOUND`,
// `INVALID_PARAMS`, `INTERNAL_ERROR`).
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

/// Twin-gate rejection. JSON-RPC reserves -32000 to -32099 for
/// server-defined errors; this server uses -32002 for "the Twin
/// gate refused the call" (missing/badly-signed identity proof, or
/// a Private operation from an untrusted device).
const GATE_ERROR: i64 = -32002;

/// Method labels this server recognises for presence attestation.
/// Mirrors `acm-twin::attestation::KNOWN_METHODS`: the label is the
/// whole claim — no biometric data of any kind is carried, checked,
/// or stored here.
const KNOWN_ATTESTATION_METHODS: &[&str] = &["os-biometric"];

/// Longest an attestation may live, in seconds. Mirrors
/// `acm-twin::attestation::MAX_VALIDITY_SECS`.
const MAX_ATTESTATION_VALIDITY_SECS: u64 = 600;

/// Clock skew tolerated between devices when checking `issued_at`.
/// Mirrors `acm-twin::attestation::MAX_CLOCK_SKEW_SECS`.
const MAX_ATTESTATION_CLOCK_SKEW_SECS: u64 = 60;

/// Errors from the MCP server. Protocol-level failures become
/// JSON-RPC errors; tool-level failures become `isError` results —
/// the two channels are kept apart deliberately (see module docs).
#[derive(Debug, Error)]
pub enum McpError {
    #[error("Twin gate rejected the call: {0}")]
    Gate(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("attestation rejected: {0}")]
    Attestation(String),
    #[error("signature verification unavailable: {0}")]
    SignatureUnavailable(String),
    #[error("AI task failed: {0}")]
    Task(#[from] crate::task::AiTaskError),
}

/// A caller that passed the Twin gate: its device id, and the trust
/// level the server's paired-device list gives it. An unknown device
/// is `Untrusted`, never paired.
#[derive(Debug, Clone)]
pub struct Caller {
    pub device_id: DeviceId,
    pub trust: TrustLevel,
}

/// One memory record, as returned by the memory tools. Mirrors the
/// shape of a `TwinMemoryStore` entry (key, value, version, writer,
/// privacy flag) without the signature — signatures live in
/// `acm-twin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemoryRecord {
    pub key: String,
    pub value: String,
    pub version: u64,
    pub private: bool,
    pub device_id: DeviceId,
}

/// The memory surface the MCP tools read and write.
///
/// The privacy rules are part of the contract, not the
/// implementation: a private write from an untrusted caller must
/// fail, and a private read by an untrusted caller must behave
/// exactly like a missing key. The built-in implementation is
/// [`InMemoryTwinMemory`]; the coordinator may substitute an adapter
/// over the real signed `TwinMemoryStore`.
pub trait McpMemoryStore {
    fn read(&self, key: &str, caller_trust: TrustLevel) -> Result<Option<MemoryRecord>, McpError>;
    fn write(
        &mut self,
        key: &str,
        value: &str,
        private: bool,
        caller_trust: TrustLevel,
        device_id: &DeviceId,
    ) -> Result<MemoryRecord, McpError>;
}

/// A versioned in-memory memory store with the Twin Memory privacy
/// rules: versions bump by 1 per write, private entries never reach
/// an untrusted caller — not even to confirm they exist.
#[derive(Debug, Default)]
pub struct InMemoryTwinMemory {
    entries: BTreeMap<String, MemoryRecord>,
}

impl InMemoryTwinMemory {
    pub fn new() -> Self {
        Self::default()
    }
}

impl McpMemoryStore for InMemoryTwinMemory {
    fn read(&self, key: &str, caller_trust: TrustLevel) -> Result<Option<MemoryRecord>, McpError> {
        match self.entries.get(key) {
            // A private entry read by an untrusted caller is
            // indistinguishable from a missing key: no leak, not
            // even of the key's existence.
            Some(entry) if entry.private && caller_trust == TrustLevel::Untrusted => Ok(None),
            Some(entry) => Ok(Some(entry.clone())),
            None => Ok(None),
        }
    }

    fn write(
        &mut self,
        key: &str,
        value: &str,
        private: bool,
        caller_trust: TrustLevel,
        device_id: &DeviceId,
    ) -> Result<MemoryRecord, McpError> {
        if private && caller_trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "private memory write refused: caller device is not paired".to_string(),
            ));
        }
        let version = self.entries.get(key).map(|e| e.version + 1).unwrap_or(1);
        let record = MemoryRecord {
            key: key.to_string(),
            value: value.to_string(),
            version,
            private,
            device_id: device_id.clone(),
        };
        self.entries.insert(key.to_string(), record.clone());
        Ok(record)
    }
}

/// A presence attestation as presented to `twin_attest_presence`.
/// Same fields as `acm-twin::attestation::Attestation`, minus the
/// dependency: the signature bytes travel with the claim but this
/// crate cannot verify them (see [`NoSignatureVerifier`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttestationClaim {
    pub attester: String,
    pub owner: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub method: String,
    pub device_id: String,
    pub peer_endpoint_id: String,
    pub transport: String,
    pub signature: Vec<u8>,
}

/// Verifies an attestation's Ed25519 signature. A separate trait
/// because `acm-ai` has no Ed25519 dependency: the coordinator
/// provides the real verifier (over
/// `acm-twin::attestation::verify_attestation`); the default
/// refuses rather than pretending to check.
pub trait AttestationVerifier {
    fn verify_signature(&self, claim: &AttestationClaim) -> Result<(), McpError>;
}

/// The default attestation verifier: always refuses. An attestation
/// whose signature cannot be checked is never accepted — the error
/// names the check that must run instead.
#[derive(Debug, Default)]
pub struct NoSignatureVerifier;

impl AttestationVerifier for NoSignatureVerifier {
    fn verify_signature(&self, _claim: &AttestationClaim) -> Result<(), McpError> {
        Err(McpError::SignatureUnavailable(
            "acm-ai cannot verify attestation signatures (no Ed25519 dependency); \
             verify with acm-twin::attestation::verify_attestation before trusting this attestation"
                .to_string(),
        ))
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The MCP server: Twin tools over stdio, behind the Twin gate.
///
/// Constructed with the local Twin's id, the known devices (the
/// paired-device list — the source of trust for the gate and for
/// routing), and a backend for routed tasks. Memory and attestation
/// verification are swappable; the defaults are the in-memory store
/// and the refusing signature verifier.
pub struct McpServer {
    twin_id: String,
    devices: Vec<KnownDevice>,
    backend: Box<dyn AiBackend>,
    memory: Box<dyn McpMemoryStore>,
    attestation_verifier: Box<dyn AttestationVerifier>,
    revoked_twin_ids: Vec<String>,
    initialized: bool,
}

impl McpServer {
    /// A server for this Twin, with the local backend (no model, no
    /// download) and the default memory store and attestation
    /// verifier. Use [`McpServer::with_backend`] for a real model.
    pub fn new(twin_id: &str, devices: Vec<KnownDevice>) -> Self {
        Self::with_backend(twin_id, devices, Box::new(LocalBackend))
    }

    pub fn with_backend(
        twin_id: &str,
        devices: Vec<KnownDevice>,
        backend: Box<dyn AiBackend>,
    ) -> Self {
        Self {
            twin_id: twin_id.to_string(),
            devices,
            backend,
            memory: Box::new(InMemoryTwinMemory::new()),
            attestation_verifier: Box::new(NoSignatureVerifier),
            revoked_twin_ids: Vec::new(),
            initialized: false,
        }
    }

    /// Substitute the memory store (e.g. an adapter over the real
    /// signed `TwinMemoryStore`, wired by the coordinator).
    pub fn with_memory_store(mut self, store: Box<dyn McpMemoryStore>) -> Self {
        self.memory = store;
        self
    }

    /// Substitute the attestation signature verifier (e.g. the real
    /// `acm-twin` verifier, wired by the coordinator).
    pub fn with_attestation_verifier(mut self, verifier: Box<dyn AttestationVerifier>) -> Self {
        self.attestation_verifier = verifier;
        self
    }

    /// Twin ids whose attestations must be refused (resolved by the
    /// revocation module; this server does not own the list).
    pub fn with_revoked_twin_ids(mut self, revoked: Vec<String>) -> Self {
        self.revoked_twin_ids = revoked;
        self
    }

    /// Handle one stdio line (one JSON-RPC message). Returns the
    /// response line, or `None` for notifications and messages that
    /// get no reply. `now_secs` is the verifier's current Unix time,
    /// passed in so attestation checks are deterministic and
    /// testable.
    pub fn handle_line(&mut self, line: &str, now_secs: u64) -> Option<String> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let value: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                return Some(error_response(
                    Value::Null,
                    PARSE_ERROR,
                    "Parse error",
                    None,
                ));
            }
        };
        let obj = match value.as_object() {
            Some(o) => o,
            None => {
                return Some(error_response(
                    Value::Null,
                    INVALID_REQUEST,
                    "Invalid Request: expected a JSON-RPC object",
                    None,
                ));
            }
        };
        if obj.get("jsonrpc").and_then(|v| v.as_str()) != Some("2.0") {
            let id = obj.get("id").cloned().unwrap_or(Value::Null);
            return Some(error_response(
                id,
                INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\"",
                None,
            ));
        }
        // A request id is a string or a number (spec: RequestId).
        // Anything else, or a missing id with no method, is not a
        // well-formed request.
        let id = obj.get("id").cloned();
        let is_request_id = matches!(id, Some(Value::String(_)) | Some(Value::Number(_)));
        let method = obj.get("method").and_then(|v| v.as_str());
        match (method, is_request_id) {
            // A message with an id and a result/error but no method
            // is a response to a request this server sent. This
            // server sends no requests, so there is nothing it could
            // answer — ignore it.
            (None, true) => None,
            (None, false) => Some(error_response(
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request: missing method",
                None,
            )),
            // A notification (no id) expects no response.
            (Some(_), false) => None,
            (Some(method), true) => {
                let id = id.unwrap();
                let params = obj.get("params").cloned().unwrap_or(Value::Null);
                match self.dispatch(method, &params, now_secs) {
                    Ok(result) => Some(success_response(id, result)),
                    Err((code, message, data)) => Some(error_response(id, code, &message, data)),
                }
            }
        }
    }

    /// Serve the stdio transport: read newline-delimited JSON-RPC
    /// messages, write one response line per request. Returns when
    /// the input ends (the client closed stdin — the spec's stdio
    /// shutdown). Nothing but MCP messages is written to stdout.
    pub fn serve_stdio<R: BufRead, W: Write>(
        &mut self,
        reader: R,
        writer: &mut W,
    ) -> io::Result<()> {
        for line in reader.lines() {
            let line = line?;
            if let Some(response) = self.handle_line(&line, now_secs()) {
                writeln!(writer, "{response}")?;
                writer.flush()?;
            }
        }
        Ok(())
    }

    /// Serve stdio on the real stdin/stdout.
    pub fn run_stdio(&mut self) -> io::Result<()> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut out = io::BufWriter::new(stdout.lock());
        self.serve_stdio(stdin.lock(), &mut out)
    }

    fn dispatch(
        &mut self,
        method: &str,
        params: &Value,
        now_secs: u64,
    ) -> Result<Value, (i64, String, Option<Value>)> {
        match method {
            "initialize" => self.handle_initialize(params),
            "ping" => Ok(json!({})),
            "tools/list" => {
                self.require_initialized()?;
                Ok(self.tools_list())
            }
            "tools/call" => self.handle_tools_call(params, now_secs),
            _ => Err((
                METHOD_NOT_FOUND,
                format!("Method not found: {method}"),
                None,
            )),
        }
    }

    fn require_initialized(&self) -> Result<(), (i64, String, Option<Value>)> {
        if self.initialized {
            Ok(())
        } else {
            Err((
                INVALID_PARAMS,
                "Server not initialized: send initialize first".to_string(),
                None,
            ))
        }
    }

    fn handle_initialize(&mut self, params: &Value) -> Result<Value, (i64, String, Option<Value>)> {
        let params = params.as_object().ok_or((
            INVALID_PARAMS,
            "initialize requires params".to_string(),
            None,
        ))?;
        let version = params
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .ok_or((
                INVALID_PARAMS,
                "initialize requires a non-empty protocolVersion".to_string(),
                None,
            ))?;
        if !params
            .get("capabilities")
            .map(|v| v.is_object())
            .unwrap_or(false)
        {
            return Err((
                INVALID_PARAMS,
                "initialize requires a capabilities object".to_string(),
                None,
            ));
        }
        let client_info = params.get("clientInfo").and_then(|v| v.as_object());
        let client_ok = client_info.is_some_and(|info| {
            info.get("name")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false)
                && info
                    .get("version")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
        });
        if !client_ok {
            return Err((
                INVALID_PARAMS,
                "initialize requires clientInfo with a non-empty name and version".to_string(),
                None,
            ));
        }
        // Version negotiation: answer the requested version if this
        // server speaks it, otherwise the latest it does speak.
        // This server speaks exactly one version, so the answer is
        // the same either way; the client decides whether to stay.
        let _ = version;
        self.initialized = true;
        Ok(json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": MCP_SERVER_NAME, "version": MCP_SERVER_VERSION },
            "instructions": format!(
                "Twin tools for {twin}. Every tools/call must carry a signed identity proof \
                 in params._meta.twin_identity (a signed capability advertisement from a \
                 paired device). Private operations are refused to untrusted devices.",
                twin = self.twin_id
            ),
        }))
    }

    /// The five Twin tools, in the shape `tools/list` returns.
    fn tools_list(&self) -> Value {
        json!({
            "tools": [
                {
                    "name": "twin_verify_identity",
                    "title": "Verify a Twin identity",
                    "description": "Verify a signed capability advertisement: checks the Ed25519 signature, that the device id is the hex of the public key, and what trust level the Twin's paired-device list gives the device. A signature proves key possession, not trust.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "signed_capability": {
                                "type": "object",
                                "description": "A signed capability advertisement (device_id, public_key, capability, signature)."
                            }
                        },
                        "required": ["signed_capability"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "verified": { "type": "boolean" },
                            "device_id": { "type": "string" },
                            "trust": { "type": "string" },
                            "reason": { "type": "string" }
                        },
                        "required": ["verified", "device_id", "trust"]
                    },
                    "annotations": { "readOnlyHint": true, "idempotentHint": true, "openWorldHint": false }
                },
                {
                    "name": "twin_route_task",
                    "title": "Route an AI task by the Twin's rules",
                    "description": "Route an AI task to the best eligible device and run it there. Sensitivity defaults to private: a private task only ever runs on a paired device, and a private task from an untrusted caller is refused before any prompt is routed.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "task_id": { "type": "string", "description": "Identifier for the task and its checkpoint." },
                            "prompt": { "type": "string", "description": "The prompt to generate from, summarise, or embed." },
                            "sensitivity": { "type": "string", "enum": ["private", "public"], "description": "Private (default) or public. Private tasks never go to untrusted devices." },
                            "kind": { "type": "string", "enum": ["generate", "summarise", "embed"], "description": "What to do with the prompt. Defaults to generate." }
                        },
                        "required": ["task_id", "prompt"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "device": { "type": "string" },
                            "output": { "type": "string" },
                            "embedding": { "type": ["array", "null"], "items": { "type": "number" } },
                            "checkpoint": {
                                "type": "object",
                                "properties": {
                                    "task_id": { "type": "string" },
                                    "progress_percent": { "type": "integer" },
                                    "completed_steps": { "type": "integer" },
                                    "total_steps": { "type": "integer" }
                                },
                                "required": ["task_id", "progress_percent", "completed_steps", "total_steps"]
                            }
                        },
                        "required": ["device", "output", "checkpoint"]
                    },
                    "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false }
                },
                {
                    "name": "twin_memory_read",
                    "title": "Read a Twin memory",
                    "description": "Read one versioned memory by key. A private memory read by an untrusted caller returns not found, the same as a missing key.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string", "description": "The memory key, e.g. pref.tone." }
                        },
                        "required": ["key"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string" },
                            "value": { "type": "string" },
                            "version": { "type": "integer" },
                            "private": { "type": "boolean" },
                            "device_id": { "type": "string" }
                        },
                        "required": ["key", "value", "version", "private", "device_id"]
                    },
                    "annotations": { "readOnlyHint": true, "idempotentHint": true, "openWorldHint": false }
                },
                {
                    "name": "twin_memory_write",
                    "title": "Write a Twin memory",
                    "description": "Write a versioned memory. The version bumps by 1 for an existing key. A private write (the default) from an untrusted caller is refused.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string", "description": "The memory key, e.g. pref.tone." },
                            "value": { "type": "string", "description": "The value to store." },
                            "private": { "type": "boolean", "description": "Whether the memory is private. Defaults to true." }
                        },
                        "required": ["key", "value"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string" },
                            "value": { "type": "string" },
                            "version": { "type": "integer" },
                            "private": { "type": "boolean" },
                            "device_id": { "type": "string" }
                        },
                        "required": ["key", "value", "version", "private", "device_id"]
                    },
                    "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false }
                },
                {
                    "name": "twin_attest_presence",
                    "title": "Verify a presence attestation",
                    "description": "Verify a signed presence attestation from a paired device: known method label, attester is its own owner, not revoked, attesting device paired, within its validity window, and the signature. The method label (e.g. os-biometric) is the whole claim — no biometric data is carried or checked.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "attestation": {
                                "type": "object",
                                "description": "A presence attestation (attester, owner, issued_at, expires_at, method, device_id, peer_endpoint_id, transport, signature)."
                            }
                        },
                        "required": ["attestation"],
                        "additionalProperties": false
                    },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "attester": { "type": "string" },
                            "owner": { "type": "string" },
                            "method": { "type": "string" },
                            "device_id": { "type": "string" },
                            "accepted": { "type": "boolean" },
                            "signature_verified": { "type": "boolean" },
                            "checks": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": ["attester", "owner", "method", "device_id", "accepted", "signature_verified", "checks"]
                    },
                    "annotations": { "readOnlyHint": true, "idempotentHint": true, "openWorldHint": false }
                }
            ]
        })
    }

    /// The Twin gate: verify the signed identity proof in
    /// `params._meta.twin_identity` and resolve the caller's trust
    /// from the paired-device list. Any failure is a protocol error
    /// (-32002): the call never reaches a tool.
    fn gate(&self, params: &Value) -> Result<Caller, (i64, String, Option<Value>)> {
        let gate_err = |msg: &str| {
            (
                GATE_ERROR,
                format!("Twin gate rejected the call: {msg}"),
                None,
            )
        };
        let proof = params
            .get("_meta")
            .and_then(|m| m.get("twin_identity"))
            .ok_or_else(|| {
                gate_err("missing signed identity proof in params._meta.twin_identity")
            })?;
        let signed: SignedCapability = serde_json::from_value(proof.clone()).map_err(|_| {
            gate_err("twin_identity is not a valid signed capability advertisement")
        })?;
        // Real Ed25519: the signature must verify, and the device
        // id must be the hex of the public key that signed it.
        signed
            .verify()
            .map_err(|e| gate_err(&format!("twin_identity signature does not verify ({e})")))?;
        let trust = self
            .devices
            .iter()
            .find(|d| d.id == signed.device_id)
            .map(|d| d.trust)
            .unwrap_or(TrustLevel::Untrusted);
        Ok(Caller {
            device_id: signed.device_id,
            trust,
        })
    }

    fn handle_tools_call(
        &mut self,
        params: &Value,
        now_secs: u64,
    ) -> Result<Value, (i64, String, Option<Value>)> {
        self.require_initialized()?;
        let params = params.as_object().ok_or((
            INVALID_PARAMS,
            "tools/call requires params".to_string(),
            None,
        ))?;
        let name = params.get("name").and_then(|v| v.as_str()).ok_or((
            INVALID_PARAMS,
            "tools/call requires a string name".to_string(),
            None,
        ))?;
        if !matches!(
            name,
            "twin_verify_identity"
                | "twin_route_task"
                | "twin_memory_read"
                | "twin_memory_write"
                | "twin_attest_presence"
        ) {
            // Unknown tools are protocol errors, per the spec's own
            // example (-32602, "Unknown tool: ...").
            return Err((INVALID_PARAMS, format!("Unknown tool: {name}"), None));
        }
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !arguments.is_object() {
            return Err((
                INVALID_PARAMS,
                "tools/call arguments must be an object".to_string(),
                None,
            ));
        }
        // The gate runs before any tool logic, on every call.
        let caller = self.gate(&Value::Object(params.clone()))?;
        let result = match name {
            "twin_verify_identity" => self.tool_verify_identity(&arguments),
            "twin_route_task" => self.tool_route_task(&arguments, &caller),
            "twin_memory_read" => self.tool_memory_read(&arguments, &caller),
            "twin_memory_write" => self.tool_memory_write(&arguments, &caller),
            "twin_attest_presence" => self.tool_attest_presence(&arguments, &caller, now_secs),
            _ => unreachable!("tool name checked above"),
        };
        // Argument-shape failures are protocol errors (-32602);
        // everything else a tool does wrong is a tool result with
        // isError, so the caller can see it and self-correct.
        match result {
            Ok(value) => Ok(tool_result(value)),
            Err(McpError::InvalidArguments(msg)) => Err((INVALID_PARAMS, msg, None)),
            Err(McpError::Gate(msg)) => Err((
                GATE_ERROR,
                format!("Twin gate rejected the call: {msg}"),
                None,
            )),
            Err(e) => Ok(tool_error(&e.to_string())),
        }
    }

    fn tool_verify_identity(&self, args: &Value) -> Result<Value, McpError> {
        let presented = args.get("signed_capability").ok_or_else(|| {
            McpError::InvalidArguments(
                "twin_verify_identity requires signed_capability".to_string(),
            )
        })?;
        let signed: SignedCapability = serde_json::from_value(presented.clone()).map_err(|_| {
            McpError::InvalidArguments(
                "signed_capability is not a valid signed capability advertisement".to_string(),
            )
        })?;
        let claimed_id = signed.device_id.0.clone();
        match signed.verify() {
            Ok(()) => {
                let trust = self
                    .devices
                    .iter()
                    .find(|d| d.id == signed.device_id)
                    .map(|d| d.trust)
                    .unwrap_or(TrustLevel::Untrusted);
                Ok(json!({
                    "verified": true,
                    "device_id": claimed_id,
                    "trust": trust_label(trust),
                }))
            }
            Err(e) => Ok(json!({
                "verified": false,
                "device_id": claimed_id,
                "trust": "untrusted",
                "reason": format!("signature does not verify ({e})"),
            })),
        }
    }

    fn tool_route_task(&self, args: &Value, caller: &Caller) -> Result<Value, McpError> {
        let task_id = required_string(args, "task_id")?;
        let prompt = required_string(args, "prompt")?;
        let sensitivity = match args.get("sensitivity").and_then(|v| v.as_str()) {
            None => Sensitivity::Private,
            Some("private") => Sensitivity::Private,
            Some("public") => Sensitivity::Public,
            Some(other) => {
                return Err(McpError::InvalidArguments(format!(
                    "sensitivity must be \"private\" or \"public\", got \"{other}\""
                )));
            }
        };
        let kind = match args.get("kind").and_then(|v| v.as_str()) {
            None => AiKind::Generate,
            Some("generate") => AiKind::Generate,
            Some("summarise") => AiKind::Summarise,
            Some("embed") => AiKind::Embed,
            Some(other) => {
                return Err(McpError::InvalidArguments(format!(
                    "kind must be \"generate\", \"summarise\" or \"embed\", got \"{other}\""
                )));
            }
        };
        // The Twin rule, enforced before routing: a private task
        // from an untrusted caller is refused, never routed.
        if sensitivity == Sensitivity::Private && caller.trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "private task refused: caller device is not paired".to_string(),
            ));
        }
        let task = AiTask {
            id: task_id,
            prompt,
            sensitivity,
            kind,
            model: self.backend.model().map(|m| m.to_string()),
        };
        // run_ai_task routes first and only then generates: the
        // prompt never reaches a backend before routing succeeds.
        let result = run_ai_task(&task, &self.devices, self.backend.as_ref())?;
        Ok(json!({
            "device": result.device.0,
            "output": result.output,
            "embedding": result.embedding,
            "checkpoint": {
                "task_id": result.checkpoint.task_id,
                "progress_percent": result.checkpoint.progress_percent,
                "completed_steps": result.checkpoint.completed_steps,
                "total_steps": result.checkpoint.total_steps,
            },
        }))
    }

    fn tool_memory_read(&self, args: &Value, caller: &Caller) -> Result<Value, McpError> {
        let key = required_string(args, "key")?;
        match self.memory.read(&key, caller.trust)? {
            Some(record) => Ok(serde_json::to_value(&record).map_err(|e| {
                McpError::InvalidArguments(format!("could not serialise memory record: {e}"))
            })?),
            None => Err(McpError::NotFound(format!("memory not found: {key}"))),
        }
    }

    fn tool_memory_write(&mut self, args: &Value, caller: &Caller) -> Result<Value, McpError> {
        let key = required_string(args, "key")?;
        let value = required_string(args, "value")?;
        let private = args
            .get("private")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        // The store enforces the same rule; checking here too keeps
        // the refusal at the gate even if the store is swapped.
        if private && caller.trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "private memory write refused: caller device is not paired".to_string(),
            ));
        }
        let record = self
            .memory
            .write(&key, &value, private, caller.trust, &caller.device_id)?;
        serde_json::to_value(&record).map_err(|e| {
            McpError::InvalidArguments(format!("could not serialise memory record: {e}"))
        })
    }

    fn tool_attest_presence(
        &self,
        args: &Value,
        caller: &Caller,
        now_secs: u64,
    ) -> Result<Value, McpError> {
        let presented = args.get("attestation").ok_or_else(|| {
            McpError::InvalidArguments("twin_attest_presence requires attestation".to_string())
        })?;
        let claim: AttestationClaim = serde_json::from_value(presented.clone()).map_err(|_| {
            McpError::InvalidArguments(
                "attestation is not a valid presence attestation".to_string(),
            )
        })?;
        // Only a paired caller may present an attestation at all.
        if caller.trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "attestation requires a paired caller device".to_string(),
            ));
        }
        // Structural checks, in the same order as
        // acm-twin::attestation::verify_attestation (minus the
        // signature, which goes through the verifier below).
        if !KNOWN_ATTESTATION_METHODS.contains(&claim.method.as_str()) {
            return Err(McpError::Attestation(format!(
                "unknown attestation method: {}",
                claim.method
            )));
        }
        if claim.owner != claim.attester {
            return Err(McpError::Attestation(
                "an attestation may only vouch for its own Twin".to_string(),
            ));
        }
        if self.revoked_twin_ids.contains(&claim.attester) {
            return Err(McpError::Attestation(
                "the attester Twin is revoked".to_string(),
            ));
        }
        let paired = self
            .devices
            .iter()
            .any(|d| d.id.0 == claim.device_id && d.trust != TrustLevel::Untrusted);
        if !paired {
            return Err(McpError::Attestation(
                "the attesting device is not in the paired-device list".to_string(),
            ));
        }
        if now_secs > claim.expires_at {
            return Err(McpError::Attestation(
                "the attestation has expired".to_string(),
            ));
        }
        if claim.issued_at > now_secs + MAX_ATTESTATION_CLOCK_SKEW_SECS {
            return Err(McpError::Attestation(
                "the attestation claims to be issued in the future".to_string(),
            ));
        }
        if claim.expires_at <= claim.issued_at
            || claim.expires_at - claim.issued_at > MAX_ATTESTATION_VALIDITY_SECS
        {
            return Err(McpError::Attestation(
                "the attestation validity window is not between 1 and 600 seconds".to_string(),
            ));
        }
        // The signature is the last check, and the one this crate
        // cannot do itself: the default verifier refuses, and only
        // a coordinator-wired verifier can pass it.
        self.attestation_verifier.verify_signature(&claim)?;
        Ok(json!({
            "attester": claim.attester,
            "owner": claim.owner,
            "method": claim.method,
            "device_id": claim.device_id,
            "accepted": true,
            "signature_verified": true,
            "checks": ["method", "owner", "revocation", "paired", "expiry", "signature"],
        }))
    }
}

fn trust_label(trust: TrustLevel) -> &'static str {
    match trust {
        TrustLevel::Untrusted => "untrusted",
        TrustLevel::Paired => "paired",
        TrustLevel::PairedWithEnclave => "paired-with-enclave",
    }
}

fn required_string(args: &Value, field: &str) -> Result<String, McpError> {
    match args.get(field).and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => Ok(s.to_string()),
        _ => Err(McpError::InvalidArguments(format!(
            "missing or empty required string argument: {field}"
        ))),
    }
}

fn success_response(id: Value, result: Value) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    }))
    .unwrap_or_else(|_| internal_error_fallback())
}

fn error_response(id: Value, code: i64, message: &str, data: Option<Value>) -> String {
    let mut error = json!({ "code": code, "message": message });
    if let Some(data) = data {
        error["data"] = data;
    }
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": error,
    }))
    .unwrap_or_else(|_| internal_error_fallback())
}

/// Fallback response when even serializing an error response fails.
/// Practically unreachable (the value is built from constants), but a
/// server must never crash on serialization.
fn internal_error_fallback() -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"Internal error\"}}}}",
        INTERNAL_ERROR
    )
}

/// A successful tool result: the structured value, plus the same
/// JSON as a text block (the spec says a tool returning structured
/// content SHOULD also return the serialized JSON as text).
fn tool_result(value: Value) -> Value {
    let text = serde_json::to_string(&value).unwrap_or_default();
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": value,
        "isError": false,
    })
}

/// A tool execution failure: a result with `isError: true`, per the
/// spec — never a JSON-RPC error, so the caller can see the failure
/// and self-correct.
fn tool_error(message: &str) -> Value {
    let text = serde_json::to_string(&json!({ "error": message })).unwrap_or_default();
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::device::Capability;
    use acm_core::identity::DeviceIdentity;

    /// Fixed "now" so attestation tests are deterministic.
    const NOW: u64 = 1_796_000_000;

    fn capability(name: &str, cores: u32) -> Capability {
        Capability {
            device_name: name.into(),
            cpu_cores: cores,
            ram_gb: 16.0,
            has_npu: false,
            battery_percent: None,
            plugged_in: true,
        }
    }

    fn known_device(identity: &DeviceIdentity, trust: TrustLevel, cores: u32) -> KnownDevice {
        KnownDevice {
            id: identity.device_id(),
            trust,
            capability: capability("device", cores),
        }
    }

    /// A server with one paired device (8 cores) and one untrusted
    /// device (64 cores), plus the identities that own them.
    fn test_server() -> (McpServer, DeviceIdentity, DeviceIdentity) {
        let paired = DeviceIdentity::generate();
        let stranger = DeviceIdentity::generate();
        let devices = vec![
            known_device(&paired, TrustLevel::Paired, 8),
            known_device(&stranger, TrustLevel::Untrusted, 64),
        ];
        let server = McpServer::new("twin-under-test", devices);
        (server, paired, stranger)
    }

    /// A signed identity proof for `identity`, as it goes in
    /// `params._meta.twin_identity`.
    fn proof(identity: &DeviceIdentity) -> Value {
        let signed = identity.sign_capability(capability("device", 8)).unwrap();
        serde_json::to_value(&signed).unwrap()
    }

    fn request(id: i64, method: &str, params: Value) -> String {
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .unwrap()
    }

    fn initialize_params() -> Value {
        json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "0.1.0" },
        })
    }

    /// Run initialize, then the given line; return the parsed
    /// response (panics if the server answers nothing).
    fn initialized_response(server: &mut McpServer, line: &str) -> Value {
        let init = request(0, "initialize", initialize_params());
        let init_resp = server.handle_line(&init, NOW).expect("initialize answers");
        let init_value: Value = serde_json::from_str(&init_resp).unwrap();
        assert!(
            init_value.get("result").is_some(),
            "init failed: {init_resp}"
        );
        let resp = server.handle_line(line, NOW).expect("expected a response");
        serde_json::from_str(&resp).unwrap()
    }

    fn call_tool(
        server: &mut McpServer,
        id: i64,
        tool: &str,
        args: Value,
        caller: &DeviceIdentity,
    ) -> Value {
        let line = request(
            id,
            "tools/call",
            json!({
                "name": tool,
                "arguments": args,
                "_meta": { "twin_identity": proof(caller) },
            }),
        );
        initialized_response(server, &line)
    }

    /// The tool result's structured JSON (from `structuredContent`,
    /// falling back to the text block).
    fn tool_payload(response: &Value) -> Value {
        response["result"]["structuredContent"].clone()
    }

    fn tool_text(response: &Value) -> String {
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string()
    }

    fn is_tool_error(response: &Value) -> bool {
        response["result"]["isError"].as_bool().unwrap_or(false)
    }

    // ---- lifecycle and protocol shape ----

    #[test]
    fn initialize_handshake_returns_protocol_version_capabilities_and_server_info() {
        let (mut server, _, _) = test_server();
        let line = request(1, "initialize", initialize_params());
        let resp = server.handle_line(&line, NOW).expect("initialize answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], 1);
        assert_eq!(value["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(
            value["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        assert_eq!(value["result"]["serverInfo"]["name"], MCP_SERVER_NAME);
        assert_eq!(value["result"]["serverInfo"]["version"], MCP_SERVER_VERSION);
        assert!(value["result"]["instructions"].as_str().is_some());
    }

    #[test]
    fn initialize_with_another_version_still_answers_with_the_supported_version() {
        let (mut server, _, _) = test_server();
        let mut params = initialize_params();
        params["protocolVersion"] = json!("2024-11-05");
        let line = request(1, "initialize", params);
        let resp = server.handle_line(&line, NOW).expect("initialize answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        // The spec: the server MUST respond with another version it
        // supports. This server speaks exactly one.
        assert_eq!(value["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
    }

    #[test]
    fn initialize_without_client_info_is_an_invalid_params_error() {
        let (mut server, _, _) = test_server();
        let line = request(
            1,
            "initialize",
            json!({ "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {} }),
        );
        let resp = server.handle_line(&line, NOW).expect("initialize answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn ping_returns_an_empty_result() {
        let (mut server, _, _) = test_server();
        let value = initialized_response(&mut server, &request(2, "ping", json!({})));
        assert_eq!(value["result"], json!({}));
    }

    #[test]
    fn tools_list_returns_all_five_tools_with_schemas() {
        let (mut server, _, _) = test_server();
        let value = initialized_response(&mut server, &request(3, "tools/list", json!({})));
        let tools = value["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 5);
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "twin_verify_identity",
                "twin_route_task",
                "twin_memory_read",
                "twin_memory_write",
                "twin_attest_presence",
            ]
        );
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["description"].as_str().is_some());
            assert!(tool["outputSchema"]["type"] == "object");
        }
    }

    #[test]
    fn tools_call_before_initialize_is_refused() {
        let (mut server, paired, _) = test_server();
        let line = request(
            1,
            "tools/call",
            json!({
                "name": "twin_memory_read",
                "arguments": { "key": "pref.tone" },
                "_meta": { "twin_identity": proof(&paired) },
            }),
        );
        let resp = server.handle_line(&line, NOW).expect("an error answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("initialize"));
    }

    #[test]
    fn malformed_json_is_a_parse_error_with_null_id() {
        let (mut server, _, _) = test_server();
        let resp = server
            .handle_line("{not json", NOW)
            .expect("parse error answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], PARSE_ERROR);
        assert_eq!(value["id"], Value::Null);
    }

    #[test]
    fn non_object_message_is_an_invalid_request() {
        let (mut server, _, _) = test_server();
        let resp = server
            .handle_line("[1, 2, 3]", NOW)
            .expect("invalid request answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], INVALID_REQUEST);
    }

    #[test]
    fn wrong_jsonrpc_version_is_an_invalid_request() {
        let (mut server, _, _) = test_server();
        let resp = server
            .handle_line(r#"{"jsonrpc": "1.0", "id": 1, "method": "ping"}"#, NOW)
            .expect("invalid request answers");
        let value: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(value["error"]["code"], INVALID_REQUEST);
        assert_eq!(value["id"], 1);
    }

    #[test]
    fn unknown_method_is_method_not_found() {
        let (mut server, _, _) = test_server();
        let value = initialized_response(&mut server, &request(9, "resources/list", json!({})));
        assert_eq!(value["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn unknown_tool_is_a_protocol_error_not_a_tool_error() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(&mut server, 5, "twin_do_anything", json!({}), &paired);
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unknown tool: twin_do_anything"));
    }

    #[test]
    fn notifications_get_no_response() {
        let (mut server, _, _) = test_server();
        // No id: a notification, even for a real method.
        assert!(server
            .handle_line(
                r#"{"jsonrpc": "2.0", "method": "notifications/initialized"}"#,
                NOW
            )
            .is_none());
        assert!(server
            .handle_line(r#"{"jsonrpc": "2.0", "method": "ping"}"#, NOW)
            .is_none());
        // A response to a request this server never sent: ignored.
        assert!(server
            .handle_line(r#"{"jsonrpc": "2.0", "id": 1, "result": {}}"#, NOW)
            .is_none());
    }

    #[test]
    fn empty_lines_are_ignored() {
        let (mut server, _, _) = test_server();
        assert!(server.handle_line("", NOW).is_none());
        assert!(server.handle_line("   ", NOW).is_none());
    }

    // ---- the Twin gate ----

    #[test]
    fn tool_call_without_an_identity_proof_is_rejected_at_the_gate() {
        let (mut server, _, _) = test_server();
        let line = request(
            1,
            "tools/call",
            json!({ "name": "twin_memory_read", "arguments": { "key": "pref.tone" } }),
        );
        let value = initialized_response(&mut server, &line);
        assert_eq!(value["error"]["code"], GATE_ERROR);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("missing signed identity proof"));
    }

    #[test]
    fn tool_call_with_a_tampered_proof_is_rejected_at_the_gate() {
        let (mut server, paired, _) = test_server();
        let mut proof_value = proof(&paired);
        // Tamper with the signature bytes after signing.
        proof_value["signature"][0] = json!(proof_value["signature"][0].as_u64().unwrap() ^ 0xff);
        let line = request(
            1,
            "tools/call",
            json!({
                "name": "twin_memory_read",
                "arguments": { "key": "pref.tone" },
                "_meta": { "twin_identity": proof_value },
            }),
        );
        let value = initialized_response(&mut server, &line);
        assert_eq!(value["error"]["code"], GATE_ERROR);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("signature does not verify"));
    }

    #[test]
    fn tool_call_with_a_proof_for_another_device_id_is_rejected() {
        let (mut server, paired, _) = test_server();
        let mut proof_value = proof(&paired);
        // Claim a different device id than the key that signed it.
        proof_value["device_id"] = json!("someone-else");
        let line = request(
            1,
            "tools/call",
            json!({
                "name": "twin_memory_read",
                "arguments": { "key": "pref.tone" },
                "_meta": { "twin_identity": proof_value },
            }),
        );
        let value = initialized_response(&mut server, &line);
        assert_eq!(value["error"]["code"], GATE_ERROR);
    }

    // ---- twin_verify_identity ----

    #[test]
    fn verify_identity_reports_a_paired_device_as_verified_and_paired() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_verify_identity",
            json!({ "signed_capability": proof(&paired) }),
            &paired,
        );
        assert!(!is_tool_error(&value));
        let payload = tool_payload(&value);
        assert_eq!(payload["verified"], true);
        assert_eq!(payload["device_id"], paired.device_id().0);
        assert_eq!(payload["trust"], "paired");
    }

    #[test]
    fn verify_identity_reports_an_untrusted_device_as_verified_but_untrusted() {
        let (mut server, paired, stranger) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_verify_identity",
            json!({ "signed_capability": proof(&stranger) }),
            &paired,
        );
        assert!(!is_tool_error(&value));
        let payload = tool_payload(&value);
        // The signature is real — key possession is proven — but
        // the device is not paired, so trust is untrusted.
        assert_eq!(payload["verified"], true);
        assert_eq!(payload["trust"], "untrusted");
    }

    #[test]
    fn verify_identity_reports_a_tampered_capability_as_not_verified() {
        let (mut server, paired, _) = test_server();
        let mut presented = proof(&paired);
        presented["capability"]["ram_gb"] = json!(1024.0);
        let value = call_tool(
            &mut server,
            1,
            "twin_verify_identity",
            json!({ "signed_capability": presented }),
            &paired,
        );
        assert!(!is_tool_error(&value));
        let payload = tool_payload(&value);
        assert_eq!(payload["verified"], false);
        assert_eq!(payload["trust"], "untrusted");
        assert!(payload["reason"].as_str().unwrap().contains("signature"));
    }

    // ---- twin_route_task ----

    #[test]
    fn private_task_from_a_paired_caller_runs_on_the_paired_device() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({
                "task_id": "t1",
                "prompt": "Summarise this. Second sentence.",
                "sensitivity": "private",
                "kind": "summarise",
            }),
            &paired,
        );
        assert!(!is_tool_error(&value), "tool failed: {}", tool_text(&value));
        let payload = tool_payload(&value);
        assert_eq!(payload["device"], paired.device_id().0);
        assert!(payload["output"]
            .as_str()
            .unwrap()
            .contains("Summarise this"));
        assert_eq!(payload["checkpoint"]["completed_steps"], 2);
        assert_eq!(payload["checkpoint"]["total_steps"], 2);
        assert_eq!(payload["checkpoint"]["progress_percent"], 100);
    }

    #[test]
    fn private_task_from_an_untrusted_caller_is_refused_before_routing() {
        let (mut server, _, stranger) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({
                "task_id": "t1",
                "prompt": "Secret prompt that must never leave paired devices.",
                "sensitivity": "private",
                "kind": "generate",
            }),
            &stranger,
        );
        assert_eq!(value["error"]["code"], GATE_ERROR);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("private task refused"));
    }

    #[test]
    fn public_task_from_an_untrusted_caller_may_use_the_fastest_device() {
        let (mut server, _, stranger) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({
                "task_id": "t1",
                "prompt": "Summarise this. Second sentence.",
                "sensitivity": "public",
                "kind": "summarise",
            }),
            &stranger,
        );
        assert!(!is_tool_error(&value), "tool failed: {}", tool_text(&value));
        let payload = tool_payload(&value);
        // The stranger's 64-core device wins routing for public work.
        assert_eq!(payload["device"], stranger.device_id().0);
    }

    #[test]
    fn route_task_with_no_eligible_device_is_a_tool_error_not_a_leak() {
        let paired = DeviceIdentity::generate();
        let devices: Vec<KnownDevice> = vec![];
        let mut server = McpServer::new("twin-under-test", devices);
        // The caller is unknown to this server, so untrusted; a
        // public task is allowed through the gate, then routing
        // finds no device at all.
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({
                "task_id": "t1",
                "prompt": "Hello.",
                "sensitivity": "public",
            }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(
            tool_text(&value).contains("NoEligibleDevice")
                || tool_text(&value).contains("no eligible device")
        );
    }

    #[test]
    fn route_task_rejects_an_unknown_sensitivity_as_invalid_params() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_route_task",
            json!({ "task_id": "t1", "prompt": "Hi.", "sensitivity": "secret" }),
            &paired,
        );
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
    }

    // ---- twin_memory_read / twin_memory_write ----

    #[test]
    fn memory_write_then_read_round_trips_with_bumping_versions() {
        let (mut server, paired, _) = test_server();
        let written = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "pref.tone", "value": "warm", "private": true }),
            &paired,
        );
        assert!(
            !is_tool_error(&written),
            "write failed: {}",
            tool_text(&written)
        );
        let record = tool_payload(&written);
        assert_eq!(record["version"], 1);
        assert_eq!(record["value"], "warm");
        assert_eq!(record["private"], true);

        let written2 = call_tool(
            &mut server,
            2,
            "twin_memory_write",
            json!({ "key": "pref.tone", "value": "direct", "private": true }),
            &paired,
        );
        assert_eq!(tool_payload(&written2)["version"], 2);

        let read = call_tool(
            &mut server,
            3,
            "twin_memory_read",
            json!({ "key": "pref.tone" }),
            &paired,
        );
        assert_eq!(tool_payload(&read)["value"], "direct");
        assert_eq!(tool_payload(&read)["version"], 2);
    }

    #[test]
    fn private_memory_write_from_an_untrusted_caller_is_refused() {
        let (mut server, _, stranger) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "secret.pin", "value": "1234", "private": true }),
            &stranger,
        );
        assert_eq!(value["error"]["code"], GATE_ERROR);
        assert!(value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("private memory write refused"));
    }

    #[test]
    fn private_memory_write_refusal_leaves_nothing_stored() {
        let (mut server, paired, stranger) = test_server();
        let refused = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "secret.pin", "value": "1234", "private": true }),
            &stranger,
        );
        assert_eq!(refused["error"]["code"], GATE_ERROR);
        let read = call_tool(
            &mut server,
            2,
            "twin_memory_read",
            json!({ "key": "secret.pin" }),
            &paired,
        );
        assert!(is_tool_error(&read));
        assert!(tool_text(&read).contains("not found"));
    }

    #[test]
    fn private_memory_read_by_an_untrusted_caller_does_not_leak_existence() {
        let (mut server, paired, stranger) = test_server();
        let written = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "secret.pin", "value": "1234", "private": true }),
            &paired,
        );
        assert!(!is_tool_error(&written));
        let read = call_tool(
            &mut server,
            2,
            "twin_memory_read",
            json!({ "key": "secret.pin" }),
            &stranger,
        );
        assert!(is_tool_error(&read));
        let text = tool_text(&read);
        assert!(text.contains("not found"));
        assert!(!text.contains("1234"), "private value leaked in error text");
    }

    #[test]
    fn public_memory_is_readable_by_an_untrusted_caller() {
        let (mut server, paired, stranger) = test_server();
        let written = call_tool(
            &mut server,
            1,
            "twin_memory_write",
            json!({ "key": "fact.city", "value": "London", "private": false }),
            &paired,
        );
        assert!(!is_tool_error(&written));
        let read = call_tool(
            &mut server,
            2,
            "twin_memory_read",
            json!({ "key": "fact.city" }),
            &stranger,
        );
        assert!(!is_tool_error(&read));
        assert_eq!(tool_payload(&read)["value"], "London");
    }

    #[test]
    fn missing_memory_key_is_a_tool_error() {
        let (mut server, paired, _) = test_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_memory_read",
            json!({ "key": "no.such.key" }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("not found"));
    }

    // ---- twin_attest_presence ----

    fn attestation_json(
        attester: &str,
        owner: &str,
        device_id: &str,
        issued_at: u64,
        expires_at: u64,
        method: &str,
    ) -> Value {
        json!({
            "attester": attester,
            "owner": owner,
            "issued_at": issued_at,
            "expires_at": expires_at,
            "method": method,
            "device_id": device_id,
            "peer_endpoint_id": "endpoint-a",
            "transport": "iroh",
            "signature": vec![0u8; 64],
        })
    }

    /// A test-only verifier that approves every signature. It proves
    /// the tool's plumbing end to end; it trusts nothing and must
    /// never be used outside tests — the real verifier is
    /// `acm-twin::attestation::verify_attestation`, wired by the
    /// coordinator.
    struct AllowAllVerifier;

    impl AttestationVerifier for AllowAllVerifier {
        fn verify_signature(&self, _claim: &AttestationClaim) -> Result<(), McpError> {
            Ok(())
        }
    }

    fn attestation_server() -> (McpServer, DeviceIdentity, DeviceIdentity) {
        let (server, paired, stranger) = test_server();
        let server = server.with_attestation_verifier(Box::new(AllowAllVerifier));
        (server, paired, stranger)
    }

    #[test]
    fn attestation_from_a_paired_device_is_accepted_when_the_verifier_passes() {
        let (mut server, paired, _) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(
            !is_tool_error(&value),
            "attest failed: {}",
            tool_text(&value)
        );
        let payload = tool_payload(&value);
        assert_eq!(payload["accepted"], true);
        assert_eq!(payload["signature_verified"], true);
        assert_eq!(payload["method"], "os-biometric");
    }

    #[test]
    fn attestation_with_the_default_verifier_is_refused_not_quietly_passed() {
        // No coordinator-wired verifier: the signature cannot be
        // checked, so the attestation is an error, never accepted.
        let (mut server, paired, _) = test_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        let text = tool_text(&value);
        assert!(text.contains("acm-twin::attestation::verify_attestation"));
    }

    #[test]
    fn expired_attestation_is_rejected() {
        let (mut server, paired, _) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW - 400, NOW - 100, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("expired"));
    }

    #[test]
    fn attestation_from_an_unpaired_device_is_rejected() {
        let (mut server, paired, stranger) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &stranger.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("not in the paired-device list"));
    }

    #[test]
    fn attestation_for_a_different_owner_is_rejected() {
        let (mut server, paired, _) = attestation_server();
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                "twin-under-test", "some-other-twin", &paired.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("own Twin"));
    }

    #[test]
    fn attestation_with_an_unknown_method_is_rejected() {
        let (mut server, paired, _) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW, NOW + 300, "retina-scan-v9"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("unknown attestation method"));
    }

    #[test]
    fn attestation_from_a_revoked_twin_is_rejected() {
        let (server, paired, _) = test_server();
        let mut server = server
            .with_attestation_verifier(Box::new(AllowAllVerifier))
            .with_revoked_twin_ids(vec!["twin-under-test".to_string()]);
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &paired.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &paired,
        );
        assert!(is_tool_error(&value));
        assert!(tool_text(&value).contains("revoked"));
    }

    #[test]
    fn attestation_from_an_untrusted_caller_is_refused_at_the_gate() {
        let (mut server, _, stranger) = attestation_server();
        let twin = "twin-under-test";
        let value = call_tool(
            &mut server,
            1,
            "twin_attest_presence",
            json!({ "attestation": attestation_json(
                twin, twin, &stranger.device_id().0, NOW, NOW + 300, "os-biometric"
            ) }),
            &stranger,
        );
        assert_eq!(value["error"]["code"], GATE_ERROR);
    }

    // ---- stdio transport ----

    #[test]
    fn serve_stdio_answers_each_line_and_ignores_notifications() {
        let (mut server, _paired, _) = test_server();
        let input = format!(
            "{}\n{}\n{}\n",
            request(1, "initialize", initialize_params()),
            r#"{"jsonrpc": "2.0", "method": "notifications/initialized"}"#,
            request(2, "ping", json!({})),
        );
        let mut output: Vec<u8> = Vec::new();
        server
            .serve_stdio(std::io::Cursor::new(input), &mut output)
            .unwrap();
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        // Two responses (initialize + ping); the notification gets none.
        assert_eq!(lines.len(), 2);
        let first: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        let second: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second["id"], 2);
        assert_eq!(second["result"], json!({}));
    }
}
