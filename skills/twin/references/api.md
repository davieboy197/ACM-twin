# Twin Skill — API reference

Every function below exists in the repo at the path given.
Checked against the source on 30 November 2026. If a function
is not listed here, do not call it — read the source first.

## `acm-twin` — the Twin itself

| Function | File | What it does |
|---|---|---|
| `TwinIdentity::generate() -> TwinIdentity` | `acm-twin/src/identity.rs` | New Twin: fresh signing + recovery Ed25519 keys. |
| `twin.twin_id() -> TwinId` | `acm-twin/src/identity.rs` | The Twin ID: hex of the signing public key (64 chars). |
| `twin.public_key_bytes() -> [u8; 32]` | `acm-twin/src/identity.rs` | Signing public key bytes. |
| `twin.recovery_public_key_bytes() -> [u8; 32]` | `acm-twin/src/identity.rs` | Recovery public key bytes. |
| `twin.signing_private_key_bytes() -> [u8; 32]` | `acm-twin/src/identity.rs` | Signing private key. Never log it. |
| `twin.recovery_private_key_bytes() -> [u8; 32]` | `acm-twin/src/identity.rs` | Recovery private key. Never log it. |
| `twin.sign_manifest(profile, context, devices) -> Result<TwinManifest, TwinError>` | `acm-twin/src/identity.rs` | Sign a manifest (main + recovery signatures). |
| `TwinIdentity::reissue_with_recovery(recovery_private_key, new_identity, profile, context, devices) -> Result<TwinManifest, TwinError>` | `acm-twin/src/identity.rs` | Reissue a Twin after the main key is lost. Keeps the old recovery public key. |
| `TwinIdentity::from_private_keys(signing_bytes, recovery_bytes) -> Result<TwinIdentity, TwinError>` | `acm-twin/src/identity.rs` | Rebuild an identity from exported keys (migration only). |
| `TwinProfile::new(display_name) -> TwinProfile` | `acm-twin/src/manifest.rs` | Profile, version 1. |
| `TwinManifest::verify(&self) -> Result<(), TwinError>` | `acm-twin/src/manifest.rs` | Verify the main signature; also checks the Twin ID is the hex of the signing key. |
| `TwinManifest::verify_recovery(&self) -> Result<(), TwinError>` | `acm-twin/src/manifest.rs` | Verify the recovery signature. Use for recovery-only manifests (no valid main signature). |
| `TwinManifest::is_paired(&self, device_id) -> bool` | `acm-twin/src/manifest.rs` | True only if the device is in the signed list with a non-`Untrusted` trust level. |
| `TwinContext::new() -> TwinContext` | `acm-twin/src/context.rs` | Empty versioned context. |
| `context.set(key, value)` | `acm-twin/src/context.rs` | Set a value, bumping its version (new key starts at 1). |
| `context.get(key) -> Option<&str>` | `acm-twin/src/context.rs` | Read a value. |
| `context.merge(other) -> Vec<String>` | `acm-twin/src/context.rs` | Merge rules: missing → take, higher version → take, lower → ignore, same version different value → conflict reported, local kept. Returns conflicting keys. |
| `TwinExport::to_json() / TwinExport::from_json(json)` | `acm-twin/src/manifest.rs` | Plain-JSON export. Contains private keys — never write to disk. |
| `EncryptedTwinExport::encrypt(export, passphrase) -> Result<EncryptedTwinExport, ExportError>` | `acm-twin/src/export.rs` | Argon2id (64 MiB, 3 iter, 1 lane) + XChaCha20-Poly1305. |
| `encrypted.decrypt(passphrase) -> Result<TwinExport, ExportError>` | `acm-twin/src/export.rs` | Wrong passphrase or tampered file fails. |

## `acm-core` — routing, pairing, self-resolution

| Function | File | What it does |
|---|---|---|
| `route_task(task, devices) -> Result<&KnownDevice, TaskError>` | `acm-core/src/task.rs` | Best eligible device. Private: paired only. Public: any. |
| `Task { id: String, sensitivity: Sensitivity, payload: String }` | `acm-core/src/task.rs` | `Sensitivity` is `Public` or `Private`. |
| `KnownDevice { id: DeviceId, trust: TrustLevel, capability: Capability }` | `acm-core/src/task.rs` | `TrustLevel`: `Untrusted`, `Paired`, `PairedWithEnclave`. |
| `Capability { device_name, cpu_cores, ram_gb, has_npu, battery_percent, plugged_in }` | `acm-core/src/device.rs` | `routing_score()`: cores + ram × 0.5 + 4 if NPU, × power factor. |
| `DeviceIdentity::generate() -> DeviceIdentity` | `acm-core/src/identity.rs` | Device keypair; id is hex of its public key. |
| `device.sign_capability(cap) -> SignedCapability` | `acm-core/src/identity.rs` | Sign a capability advertisement. |
| `PairingCode::generate() -> PairingCode` | `acm-core/src/pairing.rs` | Random 6-digit code, valid 60 seconds. |
| `PairingCode::from_number(n) -> PairingCode` | `acm-core/src/pairing.rs` | Deterministic code (tests only). |
| `code.display() -> &str` | `acm-core/src/pairing.rs` | The 6 digits, zero-padded. |
| `code.confirm(other_display) -> Result<(), PairingError>` | `acm-core/src/pairing.rs` | `Expired` after 60 s, `Mismatch` if different. |
| `fresh_nonce() -> [u8; 32]` | `acm-core/src/pairing.rs` | Fresh random 32-byte challenge. |
| `device.sign_nonce(nonce) -> SignedHandshake` | `acm-core/src/pairing.rs` | Sign a nonce with the device key. |
| `SignedHandshake::verify(&self) -> Result<(), PairingError>` | `acm-core/src/pairing.rs` | Checks the signature and that device id = hex of public key. |
| `resolve_task_failure(task, failed_device, devices, attempts_used) -> Result<Resolution, SelfResolveError>` | `acm-core/src/self_resolve.rs` | Exclude the failed device, re-route by the normal rules. |
| `Resolution::{ResumedOn(DeviceId), EscalatedToUser { reason }, GaveUpAfterRetries { attempts }}` | `acm-core/src/self_resolve.rs` | What self-resolution did. |
| `MAX_ATTEMPTS: u32 = 3` | `acm-core/src/self_resolve.rs` | Retries stop here. |
| `TaskCheckpoint::new(task_id, total_steps) -> TaskCheckpoint` | `acm-core/src/self_resolve.rs` | Checkpoint: `task_id`, `progress_percent`, `completed_steps`, `total_steps`. |
| `checkpoint.advance(steps)` / `checkpoint.is_complete()` | `acm-core/src/self_resolve.rs` | Record progress; clamped at 100%. |
| `on_wake_up(task, checkpoint, woken, resumed_elsewhere, devices) -> WakeUpDecision` | `acm-core/src/self_resolve.rs` | `ContinueOnWokenDevice`, `KeepOnCurrentDevice`, `AlreadyComplete`, `NotEligible`. |
| `FailureKind::{DeviceWentOffline, DeviceSleeping, TaskTimedOut, DeviceRejected}` | `acm-core/src/self_resolve.rs` | Recorded for later learning; does not change the resolution today. |

## `acm-net` — discovery and pairing sessions

| Function | File | What it does |
|---|---|---|
| `PairingSession::start() -> PairingSession` | `acm-net/src/lib.rs` | New pairing session with a fresh 6-digit code. |
| `session.code_display() -> &str` | `acm-net/src/lib.rs` | The code to show on both devices. |
| `session.confirm(other_display) -> Result<(), PairingError>` | `acm-net/src/lib.rs` | Both sides confirm the same code. |
| `PairingSession::answer_challenge(identity, nonce) -> SignedHandshake` | `acm-net/src/lib.rs` | Sign a nonce challenge with a device identity. |
| `PairingSession::verify_handshake(handshake) -> Result<(), PairingError>` | `acm-net/src/lib.rs` | Verify a signed handshake. |
| `register_twin_service(daemon, device_id, port) -> Result<ServiceInfo, NetError>` | `acm-net/src/lib.rs` | Advertise on the LAN (`_acm-twin._tcp.local.`). |
| `discover_twins(daemon, timeout) -> Vec<String>` | `acm-net/src/lib.rs` | Browse the LAN for Twin nodes. |
| `ACM_SERVICE_TYPE: &str = "_acm-twin._tcp.local."` | `acm-net/src/lib.rs` | The mDNS service type. |

## `acm-ai` — the local AI assistant

| Function | File | What it does |
|---|---|---|
| `AiBackend` trait: `name()`, `model()`, `generate(prompt)`, `embed(text)` | `acm-ai/src/backend.rs` | The two-method trait every backend implements. |
| `LocalBackend` | `acm-ai/src/local.rs` | No model, deterministic summaries + 8-dim hash embeddings. Tests and demos only. |
| `OllamaBackend::local(model) -> OllamaBackend` | `acm-ai/src/ollama.rs` | Real local model over `http://localhost:11434`. Default model in the demo: `qwen2.5:1.5b`. |
| `OllamaBackend::new(base_url, model)` | `acm-ai/src/ollama.rs` | Same, with an explicit base URL. |
| `run_ai_task(task, devices, backend) -> Result<AiResult, AiTaskError>` | `acm-ai/src/task.rs` | Route by the Twin first, then generate/embed. Result carries device, output, embedding, `TaskCheckpoint`. |
| `AiTask { id, prompt, sensitivity, kind, model }` | `acm-ai/src/task.rs` | `AiKind`: `Generate`, `Summarise`, `Embed`. |
| `Conversation::new()` / `add_user` / `add_assistant` / `build_prompt()` / `summarise_history(backend)` | `acm-ai/src/conversation.rs` | Multi-turn history; `build_prompt` renders `User:` / `Assistant:` lines. |
| `MemoryStore::new()` / `add_memory(text, backend)` / `retrieve(query, n, backend)` / `len()` / `entries()` | `acm-ai/src/memory.rs` | In-memory RAG store; retrieve by cosine similarity, best first. |
| `ask_with_memory(prompt, memory, backend) -> Result<(String, Vec<String>), AiError>` | `acm-ai/src/memory.rs` | Retrieve top 3 memories, prepend them verbatim into the prompt. Returns prompt + memories used. |
| `cosine_similarity(a, b) -> f32` | `acm-ai/src/memory.rs` | 1.0 identical, 0.0 unrelated. |
| `Assistant::new()` / `assistant.turn(message, task_id, sensitivity, devices, backend) -> Result<AssistantTurn, AiTaskError>` | `acm-ai/src/assistant.rs` | One full turn: history + RAG + Twin-routed generation + memory stored. |
| `run_assistant_turn(assistant, message, task_id, sensitivity, devices, backend)` | `acm-ai/src/assistant.rs` | Same turn as a free function. |
| `AssistantTurn { answer, device, checkpoint, memories_used }` | `acm-ai/src/assistant.rs` | What a turn returns. |

## The `twin` CLI (`acm-node/src/bin/twin.rs`)

| Command | What it does |
|---|---|
| `twin verify <manifest.json>` | Prints `manifest: valid` / `recovery: valid`, or `INVALID`; exit 1 on invalid. |
| `twin route <task.json> <devices.json>` | Prints `chosen: <id>`; prints `refused: no eligible device` and exits 1 when refused. |
| `twin resume <task.json> <checkpoint.json> <devices.json> <failed-device-id> [attempts-used]` | Prints `resumed_on: <id> (from step N of M)`, `escalated: <reason>`, or `gave_up_after: N attempts`. |
| `twin wake-up <task.json> <checkpoint.json> <woken.json> <devices.json> [resumed-elsewhere-device-id]` | Prints `continue_on: <id> (from step N of M)`, `keep_on: <id>`, `already_complete`, or `not_eligible: <reason>`. |

JSON shapes are in `SKILL.md` and in `acm-node/src/bin/twin.rs`.
