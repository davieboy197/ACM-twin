---
name: twin
description: Use the ACM-twin Cognitive Twin to verify a signed Twin manifest, route private tasks only to paired devices, and resume tasks that died. Use when an agent needs to check a Twin identity, decide where a private task may run, continue a checkpointed task after a device died or woke up, or run the local AI assistant behind Twin routing. Do not use for cloud AI, model training, or anything that sends private work to an untrusted device.
---

# Twin Skill

A Cognitive Twin is a personal AI identity: an Ed25519 keypair, a
profile, versioned context, and a signed list of paired devices.
The signed manifest is what travels between devices. This skill
lets an agent use a Twin without reading the whole ACM-twin repo.

The Twin is the identity layer of a personal AI that runs on your
own devices — private work never leaves a device you have paired.
The mesh, the memory and the will builder are the parts around it;
the Twin is how the agent knows who it is talking to, and who it
may trust.

## When to use this skill

- Someone asks "is this Twin real?" — verify a manifest.
- A task needs a device — route it, and refuse it if no paired
  device is eligible.
- A device died mid-task — resume it on a paired device, from
  its checkpoint, or hold it.
- A device woke up — decide whether it continues, or the task
  stays where it resumed.
- An AI question carries memory or private content — run it
  through the local assistant, routed by the Twin first.

## The three tools

The skill wraps the Rust code in one small CLI, `twin`
(`acm-node/src/bin/twin.rs`). Build it with
`cargo build -p acm-node --bin twin`. Every tool is also a Rust
function — the CLI is a thin wrapper, the crates are the truth.

### 1. `twin-verify` — is this manifest signed by the Twin?

CLI:

```sh
twin verify manifest.json
# manifest: valid
# recovery: valid
```

A tampered manifest prints `manifest: INVALID` and exits 1.
One changed byte breaks the signature — there is no "mostly
valid".

Rust (crates `acm-twin`, `acm-core`):

```rust
use acm_twin::{TwinIdentity, TwinProfile, TwinContext};

let twin = TwinIdentity::generate();
// The Twin ID is the hex of the public key. No central registry.
let id = twin.twin_id();
let manifest = twin
    .sign_manifest(TwinProfile::new("Alex"), TwinContext::new(), vec![])
    .unwrap();
assert!(manifest.verify().is_ok());
assert!(manifest.verify_recovery().is_ok());
// A device is trusted only if it is in this signed list.
assert!(manifest.is_paired(&DeviceId("laptop".into())));
```

Rules: verify with `TwinManifest::verify()` and
`verify_recovery()` — never by comparing strings, never by
trusting a device's own claim. A manifest reissued by the
recovery key alone has no valid main signature; use
`verify_recovery()` for that case. See
`examples/verify-manifest.md`.

### 2. `twin-route` — where may this task go?

CLI:

```sh
twin route task.json devices.json
# chosen: desktop
```

`task.json`:

```json
{"id": "t1", "sensitivity": "Private", "payload": "summarise my notes"}
```

`devices.json` (one entry per known device; `trust` is
`Paired`, `PairedWithEnclave` or `Untrusted`):

```json
[
  {"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null},
  {"id": "laptop", "trust": "Paired", "cpu_cores": 8, "ram_gb": 16.0, "has_npu": false, "plugged_in": true, "battery_percent": null}
]
```

A private task with only untrusted devices is refused, not
leaked: the CLI prints `refused: no eligible device` and exits
1. A refusal is an answer, not a crash.

Rust (crate `acm-core`):

```rust
use acm_core::{route_task, KnownDevice, Task, Sensitivity};

let chosen = route_task(&Task {
    id: "t1".into(),
    sensitivity: Sensitivity::Private,
    payload: "summarise my notes".into(),
}, &devices)?;
// chosen is the highest-scoring device among the *eligible*
// ones. The 64-core stranger is never eligible for a private task.
```

See `examples/route-private-task.md`.

### 3. `twin-resume` — a device died, where does the task go?

CLI:

```sh
twin resume task.json checkpoint.json devices.json desktop 1
# resumed_on: laptop (from step 6 of 10)
```

`checkpoint.json` is a `TaskCheckpoint` — it travels with the
task, not only on the device that died:

```json
{"task_id": "t1", "progress_percent": 60, "completed_steps": 6, "total_steps": 10}
```

The last two arguments are the failed device id and the
attempts used so far (default 1). The failed device is
excluded from the retry, the normal routing rules still apply,
and after `MAX_ATTEMPTS` (3) the mesh gives up instead of
retrying forever:

```sh
twin resume task.json checkpoint.json devices.json desktop 3
# gave_up_after: 3 attempts
```

If no eligible device is left, the task is held, not leaked:

```sh
# escalated: no eligible device left after laptop failed (...); task held, not leaked
```

Rust (crate `acm-core`):

```rust
use acm_core::{resolve_task_failure, Resolution, TaskCheckpoint, MAX_ATTEMPTS};

let r = resolve_task_failure(&task, &DeviceId("desktop".into()), &devices, 1)?;
assert_eq!(r, Resolution::ResumedOn(DeviceId("laptop".into())));
```

Wake-up — a device that slept and called back in. CLI:

```sh
twin wake-up task.json checkpoint.json woken.json devices.json
# continue_on: desktop (from step 6 of 10)
# (or keep_on: laptop, already_complete, not_eligible: ...)
```

Rust:

```rust
use acm_core::{on_wake_up, WakeUpDecision};

let mut checkpoint = TaskCheckpoint::new("t1", 10);
checkpoint.advance(6); // 6 of 10 steps done when it slept
let decision = on_wake_up(&task, &checkpoint, &woken_device, None, &devices);
// ContinueOnWokenDevice { device, checkpoint } — from step 6, not step 1.
// If the task already resumed elsewhere, the decision is
// KeepOnCurrentDevice — the woken device must not steal it.
// If the task is complete, AlreadyComplete. If the woken device
// is untrusted and the task is private, NotEligible.
```

## Pairing two devices

A 6-digit code, valid for 60 seconds, that both sides must
confirm — then a signed handshake (crate `acm-core`, plus
`acm-net` for the session):

```rust
use acm_core::{fresh_nonce, PairingCode};
use acm_net::PairingSession;

let session = PairingSession::start();
let shown = session.code_display().to_string();
// The same code is shown on both devices; both confirm it.
session.confirm(&shown)?;
let nonce = fresh_nonce();
let handshake = PairingSession::answer_challenge(&device_identity, &nonce);
PairingSession::verify_handshake(&handshake)?;
```

The handshake proves the other side holds its key: the
signature is checked against the claimed device id, and the
device id is the hex of the public key. A handshake with a
wrong id or a changed nonce fails.

Discovery on a LAN uses mDNS (`_acm-twin._tcp.local.`):

```rust
use acm_net::{discover_twins, register_twin_service};
```

## The local AI assistant

The assistant is the layer in front of a local model — not a
model, and never a cloud API (crate `acm-ai`):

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
// A follow-up retrieves the memory and answers from it:
let turn2 = assistant.turn(
    "What is my favourite colour?",
    "turn-2",
    Sensitivity::Private,
    &devices,
    &LocalBackend,
)?;
assert!(turn2.answer.contains("blue"));
assert!(!turn2.memories_used.is_empty());
```

One turn, in order: the message joins the conversation
history (`Conversation::add_user`, `build_prompt` renders
`User:` / `Assistant:` lines), relevant memories are
retrieved (`MemoryStore::retrieve`, cosine similarity) and
prepended verbatim by `ask_with_memory`, then the AI task is
routed by the Twin **before** any prompt reaches a backend
(`run_ai_task` — a private turn with only untrusted devices
is an error, not a leak). The answer joins the history and
the exchange is stored as a memory.

Backends: `LocalBackend` (no model, deterministic summaries
and 8-dimension hash embeddings — good for tests, not real
answers) and `OllamaBackend::local("qwen2.5:1.5b")` (a real
local model over `http://localhost:11434`; use a bigger model
such as `llama3:8b` only if the machine can hold it). If
Ollama is not running, the backend returns
`AiError::Unavailable` — never a silent cloud fallback.
Memory is in-memory only: forgotten when the process exits.

See `examples/assistant-turn.md`.

## Exporting a Twin safely

A plain `TwinExport` contains both private keys in plain
JSON. Never write it to disk unencrypted, never email it,
never put it in a new file. Use the encrypted export:

```rust
use acm_twin::{EncryptedTwinExport, TwinExport};

let export = TwinExport {
    signing_private_key: twin.signing_private_key_bytes(),
    recovery_private_key: twin.recovery_private_key_bytes(),
    manifest,
};
let encrypted = EncryptedTwinExport::encrypt(&export, "a-strong-passphrase")?;
let restored = encrypted.decrypt("a-strong-passphrase")?;
// A wrong passphrase fails: the Poly1305 tag rejects it.
assert!(encrypted.decrypt("wrong-passphrase").is_err());
```

Argon2id (64 MiB, 3 iterations, 1 lane) + XChaCha20-Poly1305.
The passphrase is the weak point — a weak one, or one stored
with the file, defeats it.

## Hard rules — never break these

1. **Never send private work to an untrusted device.** Not
   for speed, not for a bigger model, not "just this once".
   If no paired device is eligible, refuse and escalate.
2. **Never verify a signature in Python.** Signature
   verification is Rust only (`TwinManifest::verify`,
   `SignedHandshake::verify`). A bridge may summarise a
   manifest, but it must never claim it verified one.
3. **Never store a private key in plain text in a new file.**
   Use `EncryptedTwinExport`. Never write a `TwinExport`
   to disk, to a log, or into a chat message.
4. **Never claim a world first.** The skill does not prove
   one, and neither does the repo. Say what was surveyed
   and what was found, and invite argument.
5. **Never silently overwrite a conflict.** A same-version,
   different-value merge is reported (`TwinContext::merge`
   returns the conflicting keys) and the local value is kept.
6. **Never restart a task from step 1 when a checkpoint
   exists.** Continue from the checkpoint, or hold the task.
7. **Never invent an API.** If a function is not in
   `references/api.md` and not in the crates, do not call
   it — read the source first.

## What the skill does NOT do

- No new Rust code of substance. This is a wrapper and a
  document, not a new system.
- No network transport yet: no TCP/TLS paired connection
  (that is the repo's open issue #3). Pairing and routing
  are logic and tests; the live two-device exchange over a
  network is still to be proven on a real LAN.
- No OS keychain / secure-enclave storage (issue #1), no
  revocation (issue #2). Keys live in memory in the
  prototype.
- No FHE, no ZK proofs, no consensus. A signature proves
  possession of a key, not trust. Trust comes from pairing.

## References

- `references/api.md` — the exact functions, signatures and
  file paths this skill uses, checked against the source.
- `examples/verify-manifest.md` — verify a manifest, tamper
  with it, watch it fail.
- `examples/route-private-task.md` — route a private task
  past a stronger stranger.
- `examples/assistant-turn.md` — the assistant remembers
  a favourite colour across two turns.
- The repo: `README.md` (what a normal person gets),
  `COGNITIVE_TWIN.md` (the Twin in full), `RESEARCH.md`
  (invariants and the threat model), `INTEGRATION.md`
  (where the patterns came from).
