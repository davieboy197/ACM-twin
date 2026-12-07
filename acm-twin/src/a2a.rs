//! A2A (Agent-to-Agent) handshake prototype.
//!
//! Target: **A2A v1.0.0** (a2aproject/A2A, Linux Foundation), JSON-RPC 2.0
//! binding, carried over the existing iroh channel — no HTTPS, no API
//! keys, no central server. Field names were checked against the real
//! specification (`docs/specification.md`, v1.0.0) and the official Java
//! SDK's `AgentCard` record, not invented:
//!
//! - `AgentCard`: `name`, `description`, `version`,
//!   `supportedInterfaces` (each `url`, `protocolBinding`,
//!   `protocolVersion`; first entry is preferred), `capabilities`,
//!   `defaultInputModes`, `defaultOutputModes`, `skills`; optional
//!   `provider`, `documentationUrl`, `iconUrl`, `signatures`.
//! - `AgentCapabilities`: `streaming`, `pushNotifications`,
//!   `extendedAgentCard`.
//! - `AgentSkill`: `id`, `name`, `description`, `tags`, `examples`,
//!   `inputModes`, `outputModes`.
//! - `AgentCardSignature`: `protected`, `signature`, optional `header`
//!   — JWS (RFC 7515) over the card canonicalized with JCS (RFC 8785),
//!   payload = card without `signatures`, protected header carrying
//!   `alg`, `typ: "JOSE"` and `kid` (spec §8.3).
//! - JSON-RPC 2.0: `{"jsonrpc": "2.0", "id", "method", "params"}`;
//!   v1.0 method names are PascalCase: `SendMessage`, `GetTask`.
//!   `SendMessage` returns `{"task": {...}}` or `{"message": {...}}`.
//! - `Task`: `id`, `contextId`, `status`, `artifacts`, `history`,
//!   `updatedAt`. `TaskStatus`: `state`, `message`, `timestamp`.
//!   `TaskState` values are ProtoJSON `TASK_STATE_*` (`TASK_STATE_SUBMITTED`,
//!   `TASK_STATE_WORKING`, `TASK_STATE_COMPLETED`, `TASK_STATE_FAILED`,
//!   `TASK_STATE_CANCELED`, `TASK_STATE_REJECTED`,
//!   `TASK_STATE_INPUT_REQUIRED`, `TASK_STATE_AUTH_REQUIRED`).
//! - `Message`: `messageId`, `role` (`ROLE_USER` / `ROLE_AGENT`),
//!   `parts`, optional `contextId`, `taskId`. A `Part` holds exactly
//!   one of `text`, `raw`, `url`, `data` — no `kind` discriminator in
//!   v1.0 (that was v0.3).
//! - `Artifact`: `artifactId`, `name`, `parts`.
//! - JSON-RPC error codes used here are the standard ones (-32700,
//!   -32600, -32601, -32602) plus the A2A `TaskNotFoundError` (-32001).
//!   Other A2A error codes were not verified well enough to emit, so
//!   they are not used.
//!
//! Twin binding: the card is derived from the signed Twin manifest
//! (`AgentCard::from_manifest` verifies the manifest first), and
//! signed with the Twin key. The JWS `alg` is `EdDSA` (RFC 8037 —
//! the Twin key is Ed25519; the spec's examples use ES256/RS256, but
//! EdDSA is the registered JWS algorithm for this key type), and
//! `kid` is the Twin id, which is the hex of the Twin public key.
//! Verification therefore needs no JWKS fetch: the key is the id,
//! and the caller can additionally bind it to the TLS-authenticated
//! iroh endpoint id it already has.
//!
//! Deliberate deviations from a stock A2A deployment, all labelled:
//! - The `supportedInterfaces[0].url` is `iroh://<twin-id-hex>`, not
//!   an HTTPS URL. There is no HTTPS server here; the JSON-RPC
//!   endpoint is the iroh channel. A standard A2A client over HTTPS
//!   cannot dial it.
//! - No `securitySchemes` / `securityRequirements`: authentication is
//!   the iroh TLS endpoint identity plus the pairing handshake, not
//!   an HTTP/OpenAPI scheme, so there is nothing truthful to declare
//!   there.
//! - No `provider`: the Twin is a personal agent, not an organisation.
//! - Only text parts, only the unary `SendMessage` (blocking) and
//!   `GetTask` operations. Left out, with reasons, at the bottom of
//!   this module: streaming, push notifications, file/data parts,
//!   `ListTasks`, `CancelTask`, extended cards.
//!
//! Honest limits:
//! - The JCS canonicalizer is exact for the JSON this prototype
//!   produces (strings, booleans, null, arrays, objects, integers).
//!   Non-integral numbers are rejected rather than approximated,
//!   because a subtly wrong ES6 `Number::toString` would produce
//!   signatures no other implementation could verify.
//! - Key sorting in canonicalization is byte order, which equals the
//!   RFC 8785 UTF-16 code-unit order for the ASCII keys this
//!   prototype emits.
//! - A signature proves the Twin key signed the card, not that the
//!   Twin is trustworthy. Trust still comes from pairing.
//! - Live two-machine exchange is unproven in this sandbox (UDP is
//!   blocked); the round-trip test runs the same handler in-process,
//!   and `node a2a-listen` / `node a2a-send` are the real-channel
//!   form, to be run on real hardware.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::identity::{unhex, TwinError, TwinIdentity};
use crate::manifest::TwinManifest;

/// A2A protocol version this prototype speaks.
pub const A2A_PROTOCOL_VERSION: &str = "1.0";
/// Version of this agent implementation, carried in the card.
pub const A2A_CARD_VERSION: &str = "0.1.0";
/// The one skill this prototype offers: local summarisation.
pub const A2A_SKILL_SUMMARISE: &str = "summarise";

#[derive(Debug, Error, PartialEq)]
pub enum A2aError {
    #[error("agent card has no signatures")]
    Unsigned,
    #[error("signature verification failed")]
    BadSignature,
    #[error("malformed public key")]
    BadKey,
    #[error("malformed JWS protected header")]
    BadProtectedHeader,
    #[error("unsupported JWS algorithm (expected EdDSA)")]
    WrongAlgorithm,
    #[error("signature key id does not match the expected Twin id")]
    KidMismatch,
    #[error("card endpoint does not match the signing Twin id")]
    EndpointMismatch,
    #[error("not valid JSON: {0}")]
    BadJson(String),
    #[error("invalid JSON-RPC request: {0}")]
    InvalidRequest(String),
    #[error("unknown JSON-RPC method: {0}")]
    MethodNotFound(String),
    #[error("invalid parameters: {0}")]
    InvalidParams(String),
    #[error("task not found: {0}")]
    TaskNotFound(String),
    #[error("task is in a terminal state: {0}")]
    TaskTerminal(String),
    #[error("only text parts are supported")]
    UnsupportedPart,
    #[error("value cannot be canonicalized (non-integral number)")]
    Canonicalize,
    #[error("Twin manifest problem: {0}")]
    Manifest(#[from] TwinError),
}

// ── base64url (RFC 4648 §5), no padding ─────────────────────────────

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url-encode without padding, as JWS requires.
pub fn b64url_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(B64URL_ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(B64URL_ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64URL_ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL_ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

fn b64url_value(c: u8) -> Result<u32, A2aError> {
    match c {
        b'A'..=b'Z' => Ok((c - b'A') as u32),
        b'a'..=b'z' => Ok((c - b'a' + 26) as u32),
        b'0'..=b'9' => Ok((c - b'0' + 52) as u32),
        b'-' => Ok(62),
        b'_' => Ok(63),
        _ => Err(A2aError::BadProtectedHeader),
    }
}

/// Base64url-decode, accepting the unpadded JWS form. `=` padding is
/// rejected: JWS base64url has none, and accepting it would let two
/// spellings of one value through.
pub fn b64url_decode(s: &str) -> Result<Vec<u8>, A2aError> {
    if s.bytes().any(|b| b == b'=') {
        return Err(A2aError::BadProtectedHeader);
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut vals = [0u32; 4];
        for (i, &c) in chunk.iter().enumerate() {
            vals[i] = b64url_value(c)?;
        }
        let n = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    // A trailing chunk of length 1 can never be valid base64url.
    if bytes.len() % 4 == 1 {
        return Err(A2aError::BadProtectedHeader);
    }
    Ok(out)
}

// ── JCS canonicalization (RFC 8785), prototype scope ───────────────

/// Canonicalize a JSON value per RFC 8785 (JCS): object keys sorted,
/// no whitespace. Exact for the values this prototype produces; see
/// the module docs for the two documented limits (ASCII keys,
/// no non-integral numbers).
pub fn canonical_json(value: &serde_json::Value) -> Result<String, A2aError> {
    let mut out = String::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

fn write_canonical(v: &serde_json::Value, out: &mut String) -> Result<(), A2aError> {
    match v {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        serde_json::Value::Number(n) => out.push_str(&canonical_number(n)?),
        serde_json::Value::String(s) => {
            // serde_json escapes exactly the characters JCS escapes
            // (", \, and control characters), and leaves the rest raw.
            out.push_str(&serde_json::to_string(s).map_err(|_| A2aError::Canonicalize)?);
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out)?;
            }
            out.push(']');
        }
        serde_json::Value::Object(map) => {
            // Sort the keys explicitly. serde_json::Map only
            // iterates in sorted order when it is backed by a
            // BTreeMap; with the `preserve_order` feature it keeps
            // insertion order instead, and any crate in this
            // workspace enabling that feature (e.g. via
            // --all-features) would silently break canonical
            // output. Byte order equals RFC 8785's UTF-16
            // code-unit order for ASCII keys, which is all we emit.
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.as_bytes().cmp(b.as_bytes()));
            out.push('{');
            for (i, (k, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).map_err(|_| A2aError::Canonicalize)?);
                out.push(':');
                write_canonical(val, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// ES6 `Number::toString` for the numbers we can represent exactly:
/// integers, and integral floats. Anything else is refused rather
/// than approximated (see module docs).
fn canonical_number(n: &serde_json::Number) -> Result<String, A2aError> {
    if let Some(i) = n.as_i64() {
        return Ok(i.to_string());
    }
    if let Some(u) = n.as_u64() {
        return Ok(u.to_string());
    }
    let f = n.as_f64().ok_or(A2aError::Canonicalize)?;
    if !f.is_finite() || f.fract() != 0.0 || f.abs() >= 1e21 {
        return Err(A2aError::Canonicalize);
    }
    Ok(format!("{f:.0}"))
}

// ── RFC 3339 timestamps (no time crate in this workspace) ───────────

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Format a Unix timestamp as RFC 3339 UTC (`2024-03-15T10:15:00Z`),
/// the form A2A `TaskStatus.timestamp` uses.
pub fn rfc3339_from_unix(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let secs_of_day = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let (hh, mm, ss) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    format!("{year:04}-{month:02}-{day:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

pub fn rfc3339_now() -> String {
    rfc3339_from_unix(now_secs())
}

/// Days since the Unix epoch to (year, month, day). Howard Hinnant's
/// civil-from-days algorithm; valid for the whole range we can meet.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ── Agent Card (A2A §4.4) ───────────────────────────────────────────

/// One entry of `AgentCard.supportedInterfaces`: a protocol binding
/// plus the endpoint that speaks it. The first entry is preferred.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInterface {
    pub url: String,
    pub protocol_binding: String,
    pub protocol_version: String,
}

/// `AgentCard.capabilities`: streaming, push notifications and the
/// extended card are all unsupported here, so all three are `false`
/// — stated explicitly, as the spec's own signing example does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    pub streaming: bool,
    pub push_notifications: bool,
    pub extended_agent_card: bool,
}

/// `AgentCard.skills[]`: one discrete capability the agent offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub examples: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_modes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_modes: Option<Vec<String>>,
}

/// `AgentCard` (A2A §4.4.1), unsigned form. The signature lives in
/// [`SignedAgentCard`], not here, so the signed payload is exactly
/// this struct serialized — the card without `signatures`, per
/// spec §8.3.2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCard {
    pub name: String,
    pub description: String,
    pub version: String,
    pub supported_interfaces: Vec<AgentInterface>,
    pub capabilities: AgentCapabilities,
    pub default_input_modes: Vec<String>,
    pub default_output_modes: Vec<String>,
    pub skills: Vec<AgentSkill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<AgentProvider>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documentation_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

/// `AgentCard.provider`. Unused by this prototype (a personal Twin
/// has no organisation); kept because the field is part of the spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProvider {
    pub organization: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// `AgentCardSignature` (A2A §4.4.7): the JWS components. `protected`
/// and `signature` are base64url; `header` (unprotected header) is
/// not used here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCardSignature {
    pub protected: String,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<serde_json::Value>,
}

/// A signed Agent Card: the card plus its `signatures` array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedAgentCard {
    #[serde(flatten)]
    pub card: AgentCard,
    pub signatures: Vec<AgentCardSignature>,
}

impl AgentCard {
    /// Derive a card from a signed Twin manifest. The manifest is
    /// verified first: a card must never be built from a manifest
    /// whose signature does not check out.
    ///
    /// What comes from the manifest: the agent name (the Twin
    /// profile's display name) and the Twin id, which names the
    /// iroh endpoint (`iroh://<twin-id-hex>`) and becomes the
    /// signature `kid`. Everything else is fixed by what this
    /// prototype actually implements: JSON-RPC 2.0 over iroh,
    /// text in/out, one skill (`summarise`), no streaming, no push
    /// notifications, no extended card.
    pub fn from_manifest(manifest: &TwinManifest) -> Result<Self, TwinError> {
        manifest.verify()?;
        let twin_id = manifest.twin_id.0.clone();
        Ok(Self {
            name: manifest.profile.display_name.clone(),
            description: "A personal AI assistant that runs on the owner's own devices. \
                It answers and summarises locally, and only takes tasks from paired devices."
                .to_string(),
            version: A2A_CARD_VERSION.to_string(),
            supported_interfaces: vec![AgentInterface {
                // Not an HTTPS URL: there is no HTTPS server. This
                // names the iroh endpoint that speaks JSON-RPC 2.0.
                url: format!("iroh://{twin_id}"),
                protocol_binding: "JSONRPC".to_string(),
                protocol_version: A2A_PROTOCOL_VERSION.to_string(),
            }],
            capabilities: AgentCapabilities::default(),
            default_input_modes: vec!["text/plain".to_string()],
            default_output_modes: vec!["text/plain".to_string()],
            skills: vec![AgentSkill {
                id: A2A_SKILL_SUMMARISE.to_string(),
                name: "Summarise text".to_string(),
                description: "Summarise the supplied text locally on the Twin's own device. \
                    The work never leaves the owner's devices."
                    .to_string(),
                tags: vec!["summarise".to_string(), "text".to_string()],
                examples: Some(vec!["Summarise my meeting notes".to_string()]),
                input_modes: Some(vec!["text/plain".to_string()]),
                output_modes: Some(vec!["text/plain".to_string()]),
            }],
            provider: None,
            documentation_url: None,
            icon_url: None,
        })
    }

    /// The card as JSON, without signatures — the JWS payload.
    pub fn canonical_payload(&self) -> Result<String, A2aError> {
        let value = serde_json::to_value(self).map_err(|_| A2aError::Canonicalize)?;
        canonical_json(&value)
    }
}

/// Sign an Agent Card with the Twin key, JWS-style (spec §8.3.2):
/// canonicalize the card (no `signatures`), base64url it, build the
/// protected header `{"alg":"EdDSA","typ":"JOSE","kid":<twin-id>}`,
/// sign `ASCII(b64url(protected) || '.' || b64url(payload))` with
/// the Twin's Ed25519 key, and attach the result as `signatures`.
pub fn sign_agent_card(twin: &TwinIdentity, card: &AgentCard) -> Result<SignedAgentCard, A2aError> {
    let payload = card.canonical_payload()?;
    let protected_json = serde_json::json!({
        "alg": "EdDSA",
        "typ": "JOSE",
        "kid": twin.twin_id().0,
    });
    let protected = b64url_encode(protected_json.to_string().as_bytes());
    let signing_input = format!("{protected}.{}", b64url_encode(payload.as_bytes()));
    let signature = b64url_encode(&twin.sign_bytes(signing_input.as_bytes()));
    Ok(SignedAgentCard {
        card: card.clone(),
        signatures: vec![AgentCardSignature {
            protected,
            signature,
            header: None,
        }],
    })
}

/// Verify a signed Agent Card (spec §8.3.3): at least one signature
/// must check out against the canonical card payload. The `kid`
/// must be a 32-byte hex key; when `expected_twin_id` is given it
/// must equal the `kid` — that is how a caller binds the card to
/// the iroh endpoint id it already authenticated. The card's first
/// interface URL must also name that same Twin id, so a card cannot
/// be re-pointed at a different endpoint than its key.
///
/// An unsigned card (no `signatures` member) cannot even be parsed
/// as a `SignedAgentCard`; an empty `signatures` array fails here.
pub fn verify_signed_card(
    signed: &SignedAgentCard,
    expected_twin_id: Option<&str>,
) -> Result<(), A2aError> {
    if signed.signatures.is_empty() {
        return Err(A2aError::Unsigned);
    }
    let payload = signed.card.canonical_payload()?;
    let payload_b64 = b64url_encode(payload.as_bytes());
    let mut last_err = A2aError::BadSignature;
    for sig in &signed.signatures {
        match verify_one_signature(sig, &payload_b64, expected_twin_id) {
            // The signature checked out; the card must also point at
            // the endpoint its key names.
            Ok(kid) => return verify_card_endpoint(&signed.card, &kid),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn verify_one_signature(
    sig: &AgentCardSignature,
    payload_b64: &str,
    expected_twin_id: Option<&str>,
) -> Result<String, A2aError> {
    let protected_bytes = b64url_decode(&sig.protected)?;
    let protected: serde_json::Value =
        serde_json::from_slice(&protected_bytes).map_err(|e| A2aError::BadJson(e.to_string()))?;
    if protected.get("alg").and_then(|a| a.as_str()) != Some("EdDSA") {
        return Err(A2aError::WrongAlgorithm);
    }
    let kid = protected
        .get("kid")
        .and_then(|k| k.as_str())
        .ok_or(A2aError::BadProtectedHeader)?
        .to_string();
    if let Some(expected) = expected_twin_id {
        if kid != expected {
            return Err(A2aError::KidMismatch);
        }
    }
    let key_bytes = unhex(&kid).map_err(|_| A2aError::BadKey)?;
    let public_key: [u8; 32] = key_bytes.try_into().map_err(|_| A2aError::BadKey)?;
    let vk = VerifyingKey::from_bytes(&public_key).map_err(|_| A2aError::BadKey)?;
    let sig_bytes = b64url_decode(&sig.signature)?;
    let sig_array: [u8; 64] = sig_bytes.try_into().map_err(|_| A2aError::BadSignature)?;
    let signature = Signature::from_bytes(&sig_array);
    let signing_input = format!("{}.{}", sig.protected, payload_b64);
    vk.verify(signing_input.as_bytes(), &signature)
        .map_err(|_| A2aError::BadSignature)?;
    Ok(kid)
}

/// Check the card's first interface URL names the signing Twin id.
pub fn verify_card_endpoint(card: &AgentCard, twin_id: &str) -> Result<(), A2aError> {
    match card.supported_interfaces.first() {
        Some(iface) if iface.url == format!("iroh://{twin_id}") => Ok(()),
        _ => Err(A2aError::EndpointMismatch),
    }
}

// ── A2A data objects (A2A §4.1) ─────────────────────────────────────

/// `TaskState`, ProtoJSON spelling (`TASK_STATE_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskState {
    #[serde(rename = "TASK_STATE_SUBMITTED")]
    Submitted,
    #[serde(rename = "TASK_STATE_WORKING")]
    Working,
    #[serde(rename = "TASK_STATE_COMPLETED")]
    Completed,
    #[serde(rename = "TASK_STATE_FAILED")]
    Failed,
    #[serde(rename = "TASK_STATE_CANCELED")]
    Canceled,
    #[serde(rename = "TASK_STATE_REJECTED")]
    Rejected,
    #[serde(rename = "TASK_STATE_INPUT_REQUIRED")]
    InputRequired,
    #[serde(rename = "TASK_STATE_AUTH_REQUIRED")]
    AuthRequired,
}

impl TaskState {
    /// Terminal states (spec §4.1.3): the server MUST NOT accept
    /// further messages for the task.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Canceled | Self::Rejected
        )
    }
}

/// `Role`: `ROLE_USER` for client → server, `ROLE_AGENT` for the
/// agent's own turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum A2aRole {
    #[serde(rename = "ROLE_USER")]
    User,
    #[serde(rename = "ROLE_AGENT")]
    Agent,
}

/// `Part`, v1.0 form: exactly one of `text`, `raw`, `url`, `data`.
/// This prototype implements text only; a part carrying any other
/// member is rejected by [`extract_text_parts`], not silently
/// dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum A2aPart {
    Text(TextPart),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextPart {
    pub text: String,
}

impl A2aPart {
    pub fn text(text: &str) -> Self {
        A2aPart::Text(TextPart {
            text: text.to_string(),
        })
    }
}

/// `Message`: one communication turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2aMessage {
    pub message_id: String,
    pub role: A2aRole,
    pub parts: Vec<A2aPart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

impl A2aMessage {
    pub fn user_text(message_id: &str, text: &str) -> Self {
        Self {
            message_id: message_id.to_string(),
            role: A2aRole::User,
            parts: vec![A2aPart::text(text)],
            context_id: None,
            task_id: None,
        }
    }

    pub fn agent_text(message_id: &str, text: &str) -> Self {
        Self {
            message_id: message_id.to_string(),
            role: A2aRole::Agent,
            parts: vec![A2aPart::text(text)],
            context_id: None,
            task_id: None,
        }
    }

    /// The text of this message's parts, joined. Only text parts
    /// exist in this prototype, so this is the whole content.
    pub fn text_content(&self) -> String {
        self.parts
            .iter()
            .map(|p| match p {
                A2aPart::Text(t) => t.text.as_str(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// `TaskStatus`: the task's current state, an optional agent
/// message, and an RFC 3339 timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatus {
    pub state: TaskState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<A2aMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// `Artifact`: one output the agent produced for the task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2aArtifact {
    pub artifact_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parts: Vec<A2aPart>,
}

/// `Task`: the stateful unit of work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A2aTask {
    pub id: String,
    pub context_id: String,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<Vec<A2aArtifact>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<A2aMessage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

// ── JSON-RPC 2.0 envelope ───────────────────────────────────────────

/// A JSON-RPC 2.0 request. `id` is kept as a raw value so string
/// and numeric ids both round-trip.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: serde_json::Value,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

/// A JSON-RPC 2.0 response: exactly one of `result` / `error`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// A JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// Standard JSON-RPC 2.0 error codes.
pub mod rpc_codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    /// A2A `TaskNotFoundError` (§3.3.2).
    pub const TASK_NOT_FOUND: i64 = -32001;
}

fn ok_response(id: serde_json::Value, result: serde_json::Value) -> String {
    serde_json::to_string(&JsonRpcResponse {
        jsonrpc: "2.0".to_string(),
        id,
        result: Some(result),
        error: None,
    })
    .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"internal error\"}}".to_string())
}

fn err_response(id: serde_json::Value, code: i64, message: &str) -> String {
    serde_json::to_string(&JsonRpcResponse {
        jsonrpc: "2.0".to_string(),
        id,
        result: None,
        error: Some(JsonRpcError {
            code,
            message: message.to_string(),
            data: None,
        }),
    })
    .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"internal error\"}}".to_string())
}

// ── Client helpers ──────────────────────────────────────────────────

/// Build a `SendMessage` JSON-RPC 2.0 request carrying one user text
/// message. `message_id` is client-generated and must be unique
/// within the task.
pub fn build_send_message_request(
    request_id: &str,
    message: &A2aMessage,
) -> Result<String, A2aError> {
    let request = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: serde_json::Value::String(request_id.to_string()),
        method: "SendMessage".to_string(),
        params: serde_json::json!({ "message": message }),
    };
    serde_json::to_string(&request).map_err(|e| A2aError::BadJson(e.to_string()))
}

/// Parse a `SendMessage` response: either `{"task": {...}}` or an
/// error. A direct `{"message": ...}` reply (allowed by the spec for
/// simple interactions) is rejected here: this prototype always
/// answers with a task, and a bare message would leave the caller
/// with nothing to track.
pub fn parse_send_message_response(response_json: &str) -> Result<A2aTask, A2aError> {
    let response: JsonRpcResponse =
        serde_json::from_str(response_json).map_err(|e| A2aError::BadJson(e.to_string()))?;
    if let Some(err) = response.error {
        return Err(A2aError::InvalidRequest(format!(
            "remote error {}: {}",
            err.code, err.message
        )));
    }
    let result = response
        .result
        .ok_or_else(|| A2aError::InvalidRequest("response has neither result nor error".into()))?;
    if result.get("message").is_some() {
        return Err(A2aError::InvalidRequest(
            "remote answered with a bare message, not a task".into(),
        ));
    }
    let task_value = result
        .get("task")
        .ok_or_else(|| A2aError::InvalidRequest("response result has no task".into()))?;
    serde_json::from_value(task_value.clone()).map_err(|e| A2aError::BadJson(e.to_string()))
}

// ── Server ──────────────────────────────────────────────────────────

/// Pull the text out of a message's raw `parts` array. Every part
/// must be an object with a string `text` member; a part carrying
/// `raw`, `url` or `data` is rejected (file/data parts are not
/// implemented), and an empty parts array is rejected.
pub fn extract_text_parts(parts: &[serde_json::Value]) -> Result<String, A2aError> {
    if parts.is_empty() {
        return Err(A2aError::InvalidParams("message has no parts".to_string()));
    }
    let mut texts = Vec::new();
    for part in parts {
        let obj = part
            .as_object()
            .ok_or_else(|| A2aError::InvalidParams("part is not an object".to_string()))?;
        if obj.contains_key("raw") || obj.contains_key("url") || obj.contains_key("data") {
            return Err(A2aError::UnsupportedPart);
        }
        let text = obj
            .get("text")
            .and_then(|t| t.as_str())
            .ok_or_else(|| A2aError::InvalidParams("part has no text member".to_string()))?;
        texts.push(text.to_string());
    }
    Ok(texts.join("\n"))
}

/// The server side of one A2A exchange: a `SendMessage` request is
/// run synchronously through `execute` and answered with a completed
/// (or failed) `Task`; `GetTask` reads a task back. The transport
/// is whatever carries the JSON-RPC frames — here, iroh frames —
/// so this struct holds no sockets and no HTTP.
///
/// Task ids are `task-N`, context ids `ctx-N`, message ids `msg-N`:
/// counters, not UUIDs, so a round-trip test is deterministic.
/// That is a prototype simplification, not a protocol requirement.
pub struct A2aServer {
    tasks: HashMap<String, A2aTask>,
    next_id: u64,
}

impl Default for A2aServer {
    fn default() -> Self {
        Self::new()
    }
}

impl A2aServer {
    pub fn new() -> Self {
        Self {
            tasks: HashMap::new(),
            next_id: 1,
        }
    }

    fn fresh_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }

    /// Handle one JSON-RPC 2.0 request frame and return the response
    /// frame. Never panics and never returns an error: a malformed
    /// request gets a JSON-RPC error response, as the spec requires.
    pub fn handle_request(
        &mut self,
        request_json: &str,
        execute: &dyn Fn(&str) -> Result<String, String>,
    ) -> String {
        let request: JsonRpcRequest = match serde_json::from_str(request_json) {
            Ok(r) => r,
            Err(e) => {
                return err_response(
                    serde_json::Value::Null,
                    rpc_codes::PARSE_ERROR,
                    &format!("not valid JSON: {e}"),
                );
            }
        };
        if request.jsonrpc != "2.0" {
            return err_response(
                request.id,
                rpc_codes::INVALID_REQUEST,
                "jsonrpc must be \"2.0\"",
            );
        }
        match request.method.as_str() {
            "SendMessage" => self.send_message(request.id, &request.params, execute),
            "GetTask" => self.get_task(request.id, &request.params),
            other => err_response(
                request.id,
                rpc_codes::METHOD_NOT_FOUND,
                &format!("method {other} is not implemented by this prototype"),
            ),
        }
    }

    fn send_message(
        &mut self,
        id: serde_json::Value,
        params: &serde_json::Value,
        execute: &dyn Fn(&str) -> Result<String, String>,
    ) -> String {
        let message_value = match params.get("message") {
            Some(m) => m,
            None => {
                return err_response(
                    id,
                    rpc_codes::INVALID_PARAMS,
                    "SendMessage params have no message",
                );
            }
        };
        let role = message_value
            .get("role")
            .and_then(|r| r.as_str())
            .unwrap_or("");
        if role != "ROLE_USER" {
            return err_response(
                id,
                rpc_codes::INVALID_PARAMS,
                "SendMessage message role must be ROLE_USER",
            );
        }
        let parts = match message_value.get("parts").and_then(|p| p.as_array()) {
            Some(p) => p.clone(),
            None => {
                return err_response(
                    id,
                    rpc_codes::INVALID_PARAMS,
                    "SendMessage message has no parts array",
                );
            }
        };
        let text = match extract_text_parts(&parts) {
            Ok(t) => t,
            Err(A2aError::UnsupportedPart) => {
                return err_response(
                    id,
                    rpc_codes::INVALID_PARAMS,
                    "only text parts are supported by this prototype",
                );
            }
            Err(e) => {
                return err_response(id, rpc_codes::INVALID_PARAMS, &e.to_string());
            }
        };
        let message_id = message_value
            .get("messageId")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_string();
        if message_id.is_empty() {
            return err_response(id, rpc_codes::INVALID_PARAMS, "message has no messageId");
        }
        // Reuse an existing task only while it is not terminal.
        let task_id = message_value
            .get("taskId")
            .and_then(|t| t.as_str())
            .map(String::from)
            .unwrap_or_else(|| self.fresh_id("task"));
        if let Some(existing) = self.tasks.get(&task_id) {
            if existing.status.state.is_terminal() {
                return err_response(
                    id,
                    rpc_codes::INVALID_PARAMS,
                    &format!(
                        "task {task_id} is in terminal state {:?}",
                        existing.status.state
                    ),
                );
            }
        }
        let context_id = message_value
            .get("contextId")
            .and_then(|c| c.as_str())
            .map(String::from)
            .unwrap_or_else(|| self.fresh_id("ctx"));
        let mut user_message = A2aMessage::user_text(&message_id, &text);
        user_message.context_id = Some(context_id.clone());
        user_message.task_id = Some(task_id.clone());

        let now = rfc3339_now();
        let (state, artifacts, agent_message) = match execute(&text) {
            Ok(output) => {
                let artifact_id = self.fresh_id("artifact");
                let artifact = A2aArtifact {
                    artifact_id,
                    name: Some("reply".to_string()),
                    description: None,
                    parts: vec![A2aPart::text(&output)],
                };
                let agent = A2aMessage::agent_text(&self.fresh_id("msg"), &output);
                (TaskState::Completed, Some(vec![artifact]), Some(agent))
            }
            Err(e) => {
                let agent = A2aMessage::agent_text(
                    &self.fresh_id("msg"),
                    &format!("I could not run that task: {e}"),
                );
                (TaskState::Failed, None, Some(agent))
            }
        };
        let mut history = vec![user_message.clone()];
        if let Some(agent) = &agent_message {
            let mut agent = agent.clone();
            agent.context_id = Some(context_id.clone());
            agent.task_id = Some(task_id.clone());
            history.push(agent);
        }
        let task = A2aTask {
            id: task_id.clone(),
            context_id: context_id.clone(),
            status: TaskStatus {
                state,
                message: agent_message,
                timestamp: Some(now.clone()),
            },
            artifacts,
            history: Some(history),
            updated_at: Some(now),
        };
        self.tasks.insert(task_id, task.clone());
        ok_response(id, serde_json::json!({ "task": task }))
    }

    fn get_task(&self, id: serde_json::Value, params: &serde_json::Value) -> String {
        let task_id = match params.get("id").and_then(|t| t.as_str()) {
            Some(t) => t,
            None => {
                return err_response(id, rpc_codes::INVALID_PARAMS, "GetTask params have no id");
            }
        };
        match self.tasks.get(task_id) {
            Some(task) => {
                let mut task = task.clone();
                if let Some(history_length) = params.get("historyLength").and_then(|h| h.as_u64()) {
                    if let Some(history) = &mut task.history {
                        let keep = history_length as usize;
                        if history.len() > keep {
                            let skip = history.len() - keep;
                            *history = history[skip..].to_vec();
                        }
                    }
                }
                ok_response(id, serde_json::json!(task))
            }
            None => err_response(
                id,
                rpc_codes::TASK_NOT_FOUND,
                &format!("no task with id {task_id}"),
            ),
        }
    }

    /// Read-only view of the tasks this server has run, for tests.
    pub fn task(&self, id: &str) -> Option<&A2aTask> {
        self.tasks.get(id)
    }
}

// ── Left out, deliberately ──────────────────────────────────────────
//
// - `SendStreamingMessage` / `message/stream` (SSE): the iroh
//   channel carries discrete frames, not an SSE stream, and this
//   prototype runs tasks synchronously. A streaming form would need
//   a frame-per-event mapping that has not been designed.
// - Push notifications: they need a client webhook URL, which a
//   local-only Twin has no use for.
// - File (`raw` / `url`) and structured-data (`data`) parts: the
//   local backend only consumes and produces text.
// - `ListTasks`, `CancelTask`, `SubscribeToTask`, extended Agent
//   Cards, `securitySchemes`: not needed for one task exchange
//   between two paired devices, and each would be untested surface.
// - `Task.timeline` (v1.1): `history` is still populated through
//   the 1.x line, and this prototype targets 1.0.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::TwinContext;
    use crate::identity::TwinIdentity;
    use crate::manifest::{PairedDevice, TwinProfile};
    use acm_core::{DeviceId, TrustLevel};

    fn sample_manifest() -> (TwinIdentity, TwinManifest) {
        let twin = TwinIdentity::generate();
        let manifest = twin
            .sign_manifest(
                TwinProfile::new("Alex"),
                TwinContext::new(),
                vec![PairedDevice::new(
                    DeviceId("laptop-1".into()),
                    TrustLevel::Paired,
                    "laptop",
                )],
            )
            .unwrap();
        (twin, manifest)
    }

    fn sample_card() -> (TwinIdentity, AgentCard) {
        let (twin, manifest) = sample_manifest();
        let card = AgentCard::from_manifest(&manifest).unwrap();
        (twin, card)
    }

    #[test]
    fn card_derives_from_manifest() {
        let (twin, manifest) = sample_manifest();
        let card = AgentCard::from_manifest(&manifest).unwrap();
        assert_eq!(card.name, "Alex");
        assert_eq!(card.version, A2A_CARD_VERSION);
        assert_eq!(card.supported_interfaces.len(), 1);
        let iface = &card.supported_interfaces[0];
        assert_eq!(iface.url, format!("iroh://{}", twin.twin_id().0));
        assert_eq!(iface.protocol_binding, "JSONRPC");
        assert_eq!(iface.protocol_version, "1.0");
        assert_eq!(card.default_input_modes, vec!["text/plain"]);
        assert_eq!(card.default_output_modes, vec!["text/plain"]);
        assert!(!card.capabilities.streaming);
        assert!(!card.capabilities.push_notifications);
        assert!(!card.capabilities.extended_agent_card);
        assert_eq!(card.skills.len(), 1);
        assert_eq!(card.skills[0].id, "summarise");
    }

    #[test]
    fn card_from_tampered_manifest_fails() {
        let (_, mut manifest) = sample_manifest();
        manifest.profile.display_name = "Mallory".to_string();
        assert!(AgentCard::from_manifest(&manifest).is_err());
    }

    #[test]
    fn card_signing_and_verification_roundtrip() {
        let (twin, card) = sample_card();
        let signed = sign_agent_card(&twin, &card).unwrap();
        assert_eq!(signed.signatures.len(), 1);
        let protected: serde_json::Value =
            serde_json::from_slice(&b64url_decode(&signed.signatures[0].protected).unwrap())
                .unwrap();
        assert_eq!(protected["alg"], "EdDSA");
        assert_eq!(protected["typ"], "JOSE");
        assert_eq!(protected["kid"], twin.twin_id().0);
        assert!(verify_signed_card(&signed, Some(&twin.twin_id().0)).is_ok());
        // No expected id: the key in the kid still has to check out.
        assert!(verify_signed_card(&signed, None).is_ok());
    }

    #[test]
    fn card_json_uses_spec_field_names() {
        let (twin, card) = sample_card();
        let signed = sign_agent_card(&twin, &card).unwrap();
        let json = serde_json::to_string(&signed).unwrap();
        for field in [
            "\"supportedInterfaces\"",
            "\"protocolBinding\"",
            "\"protocolVersion\"",
            "\"defaultInputModes\"",
            "\"defaultOutputModes\"",
            "\"capabilities\"",
            "\"signatures\"",
            "\"protected\"",
            "\"signature\"",
        ] {
            assert!(json.contains(field), "card JSON missing {field}");
        }
        // A signed card parses back and still verifies.
        let back: SignedAgentCard = serde_json::from_str(&json).unwrap();
        assert!(verify_signed_card(&back, Some(&twin.twin_id().0)).is_ok());
    }

    #[test]
    fn tampered_card_rejected() {
        let (twin, card) = sample_card();
        let mut signed = sign_agent_card(&twin, &card).unwrap();
        signed.card.description = "A totally different agent".to_string();
        assert_eq!(
            verify_signed_card(&signed, Some(&twin.twin_id().0)),
            Err(A2aError::BadSignature)
        );
        // Tampering with the signature bytes is also rejected.
        let mut signed = sign_agent_card(&twin, &card).unwrap();
        let mut sig = signed.signatures[0].signature.clone();
        sig.push('A');
        signed.signatures[0].signature = sig;
        assert!(verify_signed_card(&signed, Some(&twin.twin_id().0)).is_err());
    }

    #[test]
    fn wrong_key_card_rejected() {
        let (twin, card) = sample_card();
        let signed = sign_agent_card(&twin, &card).unwrap();
        let other = TwinIdentity::generate();
        assert_ne!(other.twin_id(), twin.twin_id());
        // The caller expected the other Twin's card.
        assert_eq!(
            verify_signed_card(&signed, Some(&other.twin_id().0)),
            Err(A2aError::KidMismatch)
        );
        // And a card signed by the other Twin does not verify as this one.
        let other_card = AgentCard::from_manifest(
            &other
                .sign_manifest(TwinProfile::new("Alex"), TwinContext::new(), vec![])
                .unwrap(),
        )
        .unwrap();
        let other_signed = sign_agent_card(&other, &other_card).unwrap();
        assert_eq!(
            verify_signed_card(&other_signed, Some(&twin.twin_id().0)),
            Err(A2aError::KidMismatch)
        );
    }

    #[test]
    fn unsigned_card_rejected() {
        let (twin, card) = sample_card();
        // No signatures member at all: not a signed card.
        let unsigned_json = serde_json::to_string(&card).unwrap();
        assert!(serde_json::from_str::<SignedAgentCard>(&unsigned_json).is_err());
        // An empty signatures array: parses, but verification refuses it.
        let signed = SignedAgentCard {
            card,
            signatures: vec![],
        };
        assert_eq!(
            verify_signed_card(&signed, Some(&twin.twin_id().0)),
            Err(A2aError::Unsigned)
        );
    }

    #[test]
    fn endpoint_must_match_signing_twin() {
        let (twin, mut card) = sample_card();
        card.supported_interfaces[0].url =
            "iroh://0000000000000000000000000000000000000000000000000000000000000000".to_string();
        assert_eq!(
            verify_card_endpoint(&card, &twin.twin_id().0),
            Err(A2aError::EndpointMismatch)
        );
        // A card whose URL names its own Twin verifies.
        let (twin, card) = sample_card();
        assert!(verify_card_endpoint(&card, &twin.twin_id().0).is_ok());
        // A signed card whose URL names a different Twin fails
        // verification at the endpoint check — even though the
        // signature itself is valid, because it was signed after
        // the URL was re-pointed. (Re-pointing after signing fails
        // earlier, at the signature, as the tamper test shows.)
        let (twin, mut card) = sample_card();
        let other = TwinIdentity::generate();
        card.supported_interfaces[0].url = format!("iroh://{}", other.twin_id().0);
        let signed = sign_agent_card(&twin, &card).unwrap();
        assert_eq!(
            verify_signed_card(&signed, Some(&twin.twin_id().0)),
            Err(A2aError::EndpointMismatch)
        );
    }

    #[test]
    fn base64url_roundtrip() {
        for bytes in [&[][..], &[0u8][..], b"hello", &[0xff, 0xfe, 0x00, 0x80]] {
            let encoded = b64url_encode(bytes);
            assert!(!encoded.contains(['=', '+', '/']));
            assert_eq!(b64url_decode(&encoded).unwrap(), bytes);
        }
        assert!(b64url_decode("A").is_err());
        assert!(b64url_decode("AB=C").is_err());
        assert!(b64url_decode("!!!").is_err());
    }

    #[test]
    fn canonical_json_sorts_keys_and_drops_whitespace() {
        let value = serde_json::json!({"b": 1, "a": {"d": true, "c": [3, 2, "x"]}});
        assert_eq!(
            canonical_json(&value).unwrap(),
            r#"{"a":{"c":[3,2,"x"],"d":true},"b":1}"#
        );
        // Non-integral numbers are refused, not approximated.
        assert_eq!(
            canonical_json(&serde_json::json!(1.5)),
            Err(A2aError::Canonicalize)
        );
        assert_eq!(canonical_json(&serde_json::json!(2.0)).unwrap(), "2");
    }

    #[test]
    fn rfc3339_format() {
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(1_711_000_000), "2024-03-21T05:46:40Z");
        let now = rfc3339_now();
        assert!(now.len() == 20 && now.ends_with('Z') && now.contains('T'));
    }

    fn echo_execute(prompt: &str) -> Result<String, String> {
        Ok(format!("echo: {prompt}"))
    }

    #[test]
    fn task_roundtrip_in_process() {
        let mut server = A2aServer::new();
        let mut message = A2aMessage::user_text("msg-1", "summarise my notes");
        message.context_id = Some("ctx-9".to_string());
        let request = build_send_message_request("req-1", &message).unwrap();
        let request_value: serde_json::Value = serde_json::from_str(&request).unwrap();
        assert_eq!(request_value["jsonrpc"], "2.0");
        assert_eq!(request_value["method"], "SendMessage");
        assert_eq!(request_value["params"]["message"]["role"], "ROLE_USER");
        assert_eq!(
            request_value["params"]["message"]["parts"][0]["text"],
            "summarise my notes"
        );

        let response = server.handle_request(&request, &echo_execute);
        let task = parse_send_message_response(&response).unwrap();
        assert_eq!(task.status.state, TaskState::Completed);
        assert_eq!(task.context_id, "ctx-9");
        assert_eq!(task.history.as_ref().unwrap().len(), 2);
        assert_eq!(
            task.history.as_ref().unwrap()[0].text_content(),
            "summarise my notes"
        );
        let artifacts = task.artifacts.unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].name.as_deref(), Some("reply"));
        assert_eq!(
            artifacts[0].parts[0],
            A2aPart::text("echo: summarise my notes")
        );
        assert!(task.status.timestamp.is_some());
        assert!(task.updated_at.is_some());

        // The same task reads back over GetTask.
        let get = serde_json::json!({
            "jsonrpc": "2.0", "id": "req-2", "method": "GetTask",
            "params": {"id": task.id}
        })
        .to_string();
        let get_response = server.handle_request(&get, &echo_execute);
        let get_parsed: JsonRpcResponse = serde_json::from_str(&get_response).unwrap();
        assert!(get_parsed.error.is_none());
        assert_eq!(get_parsed.result.unwrap()["id"], task.id);
    }

    #[test]
    fn executor_failure_gives_failed_task() {
        let mut server = A2aServer::new();
        let message = A2aMessage::user_text("msg-1", "do the impossible");
        let request = build_send_message_request("req-1", &message).unwrap();
        let failing =
            |_: &str| -> Result<String, String> { Err("no route to a paired device".to_string()) };
        let response = server.handle_request(&request, &failing);
        let task = parse_send_message_response(&response).unwrap();
        assert_eq!(task.status.state, TaskState::Failed);
        let status_message = task.status.message.unwrap();
        assert_eq!(status_message.role, A2aRole::Agent);
        assert!(status_message.text_content().contains("no route"));
        assert!(task.artifacts.is_none());
    }

    #[test]
    fn get_task_unknown_id_is_task_not_found() {
        let mut server = A2aServer::new();
        let get = serde_json::json!({
            "jsonrpc": "2.0", "id": "req-1", "method": "GetTask",
            "params": {"id": "task-999"}
        })
        .to_string();
        let response: JsonRpcResponse =
            serde_json::from_str(&server.handle_request(&get, &echo_execute)).unwrap();
        let error = response.error.unwrap();
        assert_eq!(error.code, rpc_codes::TASK_NOT_FOUND);
        assert!(response.result.is_none());
    }

    #[test]
    fn unknown_method_and_bad_json_are_rpc_errors() {
        let mut server = A2aServer::new();
        let unknown = serde_json::json!({
            "jsonrpc": "2.0", "id": 7, "method": "SendStreamingMessage",
            "params": {}
        })
        .to_string();
        let response: JsonRpcResponse =
            serde_json::from_str(&server.handle_request(&unknown, &echo_execute)).unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::METHOD_NOT_FOUND);
        assert_eq!(response.id, serde_json::json!(7));

        let bad = server.handle_request("{not json", &echo_execute);
        let response: JsonRpcResponse = serde_json::from_str(&bad).unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::PARSE_ERROR);
    }

    #[test]
    fn non_text_part_rejected() {
        let mut server = A2aServer::new();
        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": "req-1", "method": "SendMessage",
            "params": {"message": {
                "messageId": "msg-1", "role": "ROLE_USER",
                "parts": [{"raw": "aGVsbG8=", "filename": "f.bin", "mediaType": "application/octet-stream"}]
            }}
        })
        .to_string();
        let response: JsonRpcResponse =
            serde_json::from_str(&server.handle_request(&request, &echo_execute)).unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::INVALID_PARAMS);
    }

    #[test]
    fn agent_role_message_rejected() {
        let mut server = A2aServer::new();
        let message = A2aMessage::agent_text("msg-1", "I am the agent");
        let request = build_send_message_request("req-1", &message).unwrap();
        let response: JsonRpcResponse =
            serde_json::from_str(&server.handle_request(&request, &echo_execute)).unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::INVALID_PARAMS);
    }

    #[test]
    fn message_to_terminal_task_rejected() {
        let mut server = A2aServer::new();
        let first = A2aMessage::user_text("msg-1", "hello");
        let response = server.handle_request(
            &build_send_message_request("req-1", &first).unwrap(),
            &echo_execute,
        );
        let task = parse_send_message_response(&response).unwrap();
        assert_eq!(task.status.state, TaskState::Completed);

        let mut follow_up = A2aMessage::user_text("msg-2", "and again");
        follow_up.task_id = Some(task.id.clone());
        let response: JsonRpcResponse = serde_json::from_str(&server.handle_request(
            &build_send_message_request("req-2", &follow_up).unwrap(),
            &echo_execute,
        ))
        .unwrap();
        assert_eq!(response.error.unwrap().code, rpc_codes::INVALID_PARAMS);
    }

    #[test]
    fn extract_text_parts_joins_text_and_rejects_empty() {
        let parts = vec![
            serde_json::json!({"text": "one"}),
            serde_json::json!({"text": "two"}),
        ];
        assert_eq!(extract_text_parts(&parts).unwrap(), "one\ntwo");
        assert!(extract_text_parts(&[]).is_err());
        assert_eq!(
            extract_text_parts(&[serde_json::json!({"data": {"a": 1}})]),
            Err(A2aError::UnsupportedPart)
        );
    }
}
